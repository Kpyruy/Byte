use super::{LoginField, Requests, Result, connected, decode, encode, error, owner_id, timed};
use grammers_client::{
    InvocationError,
    session::{Session, storages::MemorySession},
    tl::{
        enums::{
            PasswordKdfAlgo,
            account::Password as PasswordResponse,
            auth::{Authorization, SentCode, SentCodeType},
        },
        functions::{
            account::GetPassword,
            auth::{CheckPassword, LogOut, SendCode, SignIn},
        },
        types::{CodeSettings, InputCheckPasswordSrp},
    },
};
use grammers_crypto::two_factor_auth::{calculate_2fa, check_p_and_g};
use zeroize::{Zeroize, Zeroizing};

/// Prompt on the local terminal and persist a verified session before reporting success.
pub fn login(
    mut ask: impl FnMut(LoginField<'_>) -> Result<Zeroizing<String>>,
    save: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    login_account(None, &mut ask, save)
}

/// Replace a revoked authorization only after successfully signing in to its owner.
pub fn relogin(
    previous: &[u8],
    ask: impl FnMut(LoginField<'_>) -> Result<Zeroizing<String>>,
    save: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    let (_, owner, _) = decode(previous)?;
    login_account(Some(owner), ask, save)
}

fn login_account(
    expected: Option<i64>,
    mut ask: impl FnMut(LoginField<'_>) -> Result<Zeroizing<String>>,
    save: impl FnOnce(&[u8]) -> Result<()>,
) -> Result<()> {
    let api = ask(LoginField::ApiId)?;
    if !LoginField::ApiId.valid(&api) {
        return Err("invalid API ID");
    }
    let api_id = api.parse::<i32>().map_err(|_| "invalid API ID")?;
    let mut hash = ask(LoginField::ApiHash)?;
    if !LoginField::ApiHash.valid(&hash) {
        return Err("invalid API hash");
    }
    let mut phone = ask(LoginField::Phone)?;
    if !LoginField::Phone.valid(&phone) {
        return Err("invalid phone number");
    }
    if !phone.starts_with('+') {
        phone.insert(0, '+');
    }
    let request = phone_request(api_id, &mut hash, &mut phone);
    connected(
        api_id,
        MemorySession::default(),
        async move |client, session, handle, _| {
            let migrate = async |dc| {
                if session
                    .dc_option(dc)
                    .map_err(|_| "invalid Telegram data center")?
                    .is_none()
                {
                    return Err("invalid Telegram data center");
                }
                let old = session
                    .home_dc_id()
                    .map_err(|_| "invalid Telegram data center")?;
                if old == dc {
                    return Err("invalid Telegram data center migration");
                }
                handle.disconnect_from_dc(old);
                session
                    .set_home_dc_id(dc)
                    .await
                    .map_err(|_| "could not change Telegram data center")
            };
            let auth = authorize(client, request, &mut ask, migrate).await?;
            store_authorization(client, auth, expected, |owner| {
                encode(session, api_id, owner).and_then(|bytes| save(&bytes))
            })
            .await
        },
    )
}

pub(super) fn phone_request(api_id: i32, hash: &mut String, phone: &mut String) -> SendCode {
    SendCode {
        phone_number: std::mem::take(phone),
        api_id,
        api_hash: std::mem::take(hash),
        settings: CodeSettings {
            allow_flashcall: false,
            current_number: false,
            allow_app_hash: false,
            allow_missed_call: false,
            allow_firebase: false,
            logout_tokens: None,
            token: None,
            app_sandbox: None,
            unknown_number: false,
        }
        .into(),
    }
}

// grammers 0.12.0 panics on alternate SentCode and CheckPassword replies.
async fn authorize(
    requests: &impl Requests,
    request: SendCode,
    ask: &mut impl FnMut(LoginField<'_>) -> Result<Zeroizing<String>>,
    migrate: impl AsyncFnOnce(i32) -> Result<()>,
) -> Result<Authorization> {
    authorize_async(
        requests,
        request,
        &mut async |field, _| ask(field),
        migrate,
        false,
        &error,
    )
    .await
}

pub(super) async fn authorize_async(
    requests: &impl Requests,
    mut request: SendCode,
    ask: &mut impl AsyncFnMut(LoginField<'_>, bool) -> Result<Zeroizing<String>>,
    migrate: impl AsyncFnOnce(i32) -> Result<()>,
    web: bool,
    classify: &impl Fn(InvocationError) -> &'static str,
) -> Result<Authorization> {
    let send = async || {
        let began = std::time::Instant::now();
        let reply = timed(requests.request(&request)).await;
        if web {
            eprintln!("Web sign-in sendCode: {} ms", began.elapsed().as_millis());
        }
        reply
    };
    let response = async {
        let response = send().await?;
        if let Err(InvocationError::Rpc(err)) = &response
            && err.code == 303
        {
            let dc = err
                .value
                .and_then(|number| i32::try_from(number).ok())
                .ok_or("invalid Telegram data center migration")?;
            let began = std::time::Instant::now();
            let migrated = migrate(dc).await;
            if web {
                eprintln!(
                    "Web sign-in data center switch: {} ms",
                    began.elapsed().as_millis()
                );
            }
            migrated?;
            send().await?.map_err(classify)
        } else {
            response.map_err(classify)
        }
    }
    .await;
    request.api_hash.zeroize();
    let mut phone = Zeroizing::new(std::mem::take(&mut request.phone_number));
    let challenge = match response? {
        SentCode::Code(challenge) => challenge,
        SentCode::Success(success) => return Ok(success.authorization),
        SentCode::PaymentRequired(mut payment) => {
            payment.phone_code_hash.zeroize();
            return Err("Telegram requires payment to deliver the login code");
        }
    };

    let mut code_hash = Zeroizing::new(challenge.phone_code_hash);
    if web
        && !matches!(
            challenge.r#type,
            SentCodeType::App(_) | SentCodeType::Sms(_) | SentCodeType::Call(_)
        )
    {
        return Err("unsupported web code delivery");
    }
    let mut code = ask(LoginField::Code, false).await?;
    let mut sign_in = SignIn {
        phone_number: std::mem::take(&mut *phone),
        phone_code_hash: std::mem::take(&mut *code_hash),
        phone_code: Some(std::mem::take(&mut *code)),
        email_verification: None,
    };
    let response = timed(requests.request(&sign_in)).await;
    sign_in.phone_number.zeroize();
    sign_in.phone_code_hash.zeroize();
    sign_in.phone_code.zeroize();
    match response? {
        Err(err) if err.is("SESSION_PASSWORD_NEEDED") => {
            password(requests, ask, classify, web).await
        }
        response => response.map_err(classify),
    }
}

pub(super) async fn password(
    requests: &impl Requests,
    ask: &mut impl AsyncFnMut(LoginField<'_>, bool) -> Result<Zeroizing<String>>,
    classify: &impl Fn(InvocationError) -> &'static str,
    retry_invalid: bool,
) -> Result<Authorization> {
    let mut rejected = false;
    loop {
        let PasswordResponse::Password(challenge) = timed(requests.request(&GetPassword {}))
            .await?
            .map_err(classify)?;
        let Some(PasswordKdfAlgo::Sha256Sha256Pbkdf2Hmacsha512iter100000Sha256ModPow(algo)) =
            challenge.current_algo
        else {
            return Err("unsupported Telegram 2FA method");
        };
        let (Some(srp_id), Some(srp_b)) = (challenge.srp_id, challenge.srp_b) else {
            return Err("invalid Telegram 2FA challenge");
        };
        if !(2..=7).contains(&algo.g)
            || srp_b.is_empty()
            || srp_b.len() > 256
            || challenge.secure_random.is_empty()
            || challenge.secure_random.len() > 256
            || !check_p_and_g(&algo.p, &algo.g)
        {
            return Err("invalid Telegram 2FA challenge");
        }
        let passphrase = ask(LoginField::Password(challenge.hint.as_deref()), rejected).await?;
        let (m1, a) = calculate_2fa(
            &algo.salt1,
            &algo.salt2,
            &algo.p,
            &algo.g,
            srp_b,
            challenge.secure_random,
            passphrase.as_bytes(),
        );
        drop(passphrase);
        let proof = InputCheckPasswordSrp {
            srp_id,
            a: a.to_vec(),
            m1: m1.to_vec(),
        }
        .into();
        let mut check = CheckPassword { password: proof };
        let response = timed(requests.request(&check)).await;
        if let grammers_client::tl::enums::InputCheckPasswordSrp::Srp(proof) = &mut check.password {
            proof.a.zeroize();
            proof.m1.zeroize();
        }
        match response? {
            Err(err) if retry_invalid && err.is("PASSWORD_HASH_INVALID") => rejected = true,
            response => return response.map_err(classify),
        }
    }
}

pub(super) async fn store_authorization(
    requests: &impl Requests,
    authorization: Authorization,
    expected: Option<i64>,
    save: impl FnOnce(i64) -> Result<()>,
) -> Result<()> {
    let Authorization::Authorization(authorization) = authorization else {
        return Err("an existing Telegram account is required");
    };
    let saved = owner_id(&authorization.user).and_then(|owner| {
        if expected.is_some_and(|expected| owner != expected) {
            return Err("sign in to the account that owns this profile");
        }
        save(owner)
    });
    if saved.is_err() && !matches!(timed(requests.request(&LogOut {})).await, Ok(Ok(_))) {
        return Err("session not saved. Revoke the new session in Telegram Settings > Devices");
    }
    saved
}

#[cfg(all(test, byte_local_tests))]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/unit/login.rs"));
