use byte::{
    profile::Profile,
    storage::{SessionKey, Storage},
};
use byte_telegram::auth::{self, LoginField, SessionStatus};
use rpassword as hidden_input;
use std::{
    env,
    io::{self, IsTerminal},
};
use zeroize::Zeroizing;

mod qr;

struct LoginUi {
    color: bool,
}

impl LoginUi {
    fn new(terminal: bool) -> Self {
        Self {
            color: terminal
                && env::var_os("NO_COLOR").is_none()
                && env::var("TERM").as_deref() != Ok("dumb"),
        }
    }

    fn paint(&self, style: &str, text: &str) -> String {
        if self.color {
            format!("\x1b[{style}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    fn header(&self, preview: bool) -> String {
        let mode = if preview {
            "PREVIEW · offline, no session access"
        } else {
            "Input is masked · Press Enter on an empty field to cancel"
        };
        format!(
            "\n  {}  {}\n  {mode}\n",
            self.paint("1;96", "◆ BYTE"),
            self.paint("1", "Sign in to Telegram")
        )
    }

    fn step(&self, field: LoginField<'_>) -> String {
        use LoginField::*;
        let (step, help) = match field {
            ApiId => (
                "1 / 3   Application",
                "Get your API ID and API hash at https://my.telegram.org/apps",
            ),
            ApiHash => return String::new(),
            Phone => (
                "2 / 3   Phone number",
                "Include your country code. The leading + is optional. No spaces.",
            ),
            Code => ("3 / 3   Verification", "Enter the code Telegram sent you."),
            Password(hint) => {
                let clean = safe_hint(hint.unwrap_or_default());
                let help = if clean.is_empty() {
                    "Enter your Telegram cloud password.".into()
                } else {
                    format!("Telegram hint · {clean}")
                };
                return format!(
                    "\n  {}\n  {help}\n",
                    self.paint("1;96", "Two-step verification")
                );
            }
        };
        format!("\n  {}\n  {help}\n", self.paint("1;96", step))
    }

    fn confirmation(&self, field: LoginField<'_>, value: &str) -> String {
        let mask = match field {
            LoginField::Code | LoginField::Password(_) => "hidden".to_owned(),
            _ if value.len() >= 7 && value.is_ascii() && field.valid(value) => {
                format!("{}••••{}", &value[..2], &value[value.len() - 2..])
            }
            _ => "••••".to_owned(),
        };
        format!(
            "  {} {:<12} {}",
            self.paint("92", "✓"),
            label(field),
            self.paint("1", &mask)
        )
    }

    fn ask(&self, field: LoginField<'_>) -> Result<Zeroizing<String>, &'static str> {
        eprint!("{}", self.step(field));
        loop {
            let config = hidden_input::ConfigBuilder::new();
            let config = match field {
                LoginField::Password(_) | LoginField::Code => config.password_feedback_hide(),
                _ => config.password_feedback_mask('•'),
            };
            let prompt = format!("  {} {}  ", self.paint("1;96", "›"), label(field));
            let value = Zeroizing::new(
                hidden_input::prompt_password_with_config(prompt, config.build()).map_err(
                    |error| {
                        if error.kind() == io::ErrorKind::Interrupted {
                            "Login cancelled"
                        } else {
                            "Could not read terminal input"
                        }
                    },
                )?,
            );
            if value.is_empty() {
                return Err("Login cancelled");
            }
            if self.color {
                eprint!("\x1b[1A\r\x1b[2K");
            }
            if field.valid(&value) {
                eprintln!("{}", self.confirmation(field, &value));
                match field {
                    LoginField::Phone => eprintln!("  Requesting a code from Telegram…"),
                    LoginField::Password(_) | LoginField::Code => eprintln!("  Verifying…"),
                    _ => {}
                }
                return Ok(value);
            }
            let message = match field {
                LoginField::ApiId => "API ID must be a positive integer.",
                LoginField::ApiHash => "API hash must contain 32 hexadecimal characters.",
                LoginField::Phone => "Enter 2–15 digits, optionally starting with +.",
                _ => "Enter a value.",
            };
            eprintln!("  {} {message}", self.paint("93", "!"));
        }
    }

    fn success(&self) -> String {
        format!(
            "\n  {}\n  Check session  {}\n",
            self.paint("1;92", "✓ Signed in · Session encrypted"),
            self.paint("1", "./target/debug/byte status")
        )
    }
}

fn label(field: LoginField<'_>) -> &'static str {
    match field {
        LoginField::ApiId => "API ID",
        LoginField::ApiHash => "API hash",
        LoginField::Phone => "Phone",
        LoginField::Code => "Code",
        LoginField::Password(_) => "2FA password",
    }
}

fn safe_hint(hint: &str) -> String {
    hint.chars()
        .take(80)
        .map(|c| match c {
            '\u{061c}'
            | '\u{200e}'
            | '\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2066}'..='\u{2069}' => ' ',
            _ if c.is_control() => ' ',
            _ => c,
        })
        .collect::<String>()
        .trim()
        .to_owned()
}

pub(super) fn preview() {
    use LoginField::*;
    let ui = LoginUi::new(io::stdout().is_terminal());
    print!("{}", ui.header(true));
    for (field, sample) in [
        (ApiId, "12345678"),
        (ApiHash, "0123456789abcdef0123456789abcdef"),
        (Phone, "+12025550123"),
        (Code, ""),
        (Password(Some("My first band")), ""),
    ] {
        println!("{}{}", ui.step(field), ui.confirmation(field, sample));
    }
    print!("{}", ui.success());
    println!("  End of preview · Your session is unchanged.");
}

pub(super) fn telegram(cmd: &str) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    telegram_with(cmd, false)
}

pub(super) fn telegram_qr() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    telegram_with("login", true)
}

fn telegram_with(cmd: &str, qr: bool) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if cmd == "login" && (!io::stdin().is_terminal() || !io::stderr().is_terminal()) {
        return Err("login requires a private interactive terminal".into());
    }
    if qr {
        qr::check_terminal()?;
    }
    let profile = Profile::from_env()?;
    let _lock = profile.lock()?;
    let mut db = profile.open()?;
    let ui = LoginUi::new(io::stderr().is_terminal());
    telegram_session(
        cmd,
        &mut db,
        &ui,
        |create| profile.session_key(create),
        auth::check,
        |previous, db, key| {
            eprint!("{}", ui.header(false));
            let save = |bytes: &[u8]| {
                db.save_session(key, bytes)
                    .map_err(|_| "could not save the session")
            };
            if qr {
                qr::login(&ui, previous, save)?;
            } else {
                match previous {
                    Some(bytes) => auth::relogin(bytes, |field| ui.ask(field), save)?,
                    None => auth::login(|field| ui.ask(field), save)?,
                }
            }
            eprint!("{}", ui.success());
            if !io::stdout().is_terminal() {
                println!("Signed in");
            }
            Ok(())
        },
    )
}

fn telegram_session(
    cmd: &str,
    db: &mut Storage,
    ui: &LoginUi,
    key: impl FnOnce(bool) -> Result<SessionKey, Box<dyn std::error::Error + Send + Sync>>,
    check: impl FnOnce(&[u8], bool) -> Result<SessionStatus, &'static str>,
    sign_in: impl FnOnce(Option<&[u8]>, &mut Storage, &SessionKey) -> Result<(), &'static str>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if !db.has_session()? {
        if cmd != "login" {
            return Err("no saved session".into());
        }
        sign_in(None, db, &key(true)?)?;
        return Ok(());
    }

    let key = key(false)?;
    let bytes = db.load_session(&key)?.ok_or("missing session")?;
    if cmd == "login" {
        eprintln!(
            "\n  {}  Sign in to Telegram\n  Checking your saved session…",
            ui.paint("1;96", "◆ BYTE")
        );
    }
    let status = check(&bytes, cmd == "logout")?;
    match (cmd, status) {
        ("logout", SessionStatus::SignedOut | SessionStatus::Revoked) => {
            db.remove_session(&key, &bytes)?;
            println!("Signed out");
        }
        ("login", SessionStatus::Revoked) => {
            eprintln!("  Telegram session is no longer authorized. Sign in again.");
            sign_in(Some(&bytes), db, &key)?;
        }
        ("status", SessionStatus::Revoked) => {
            return Err(
                "Telegram session is no longer authorized. Run byte login to sign in again".into(),
            );
        }
        ("login", SessionStatus::Authorized) => {
            eprintln!(
                "  {}\n  Preview login  ./target/debug/byte login --preview\n",
                ui.paint("1;92", "✓ Session active")
            );
            if !io::stdout().is_terminal() {
                println!("Authorized");
            }
        }
        ("status", SessionStatus::Authorized) => println!("Authorized"),
        _ => return Err("unexpected session status".into()),
    }
    Ok(())
}

#[cfg(all(test, byte_local_tests))]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/unit/login.rs"));
