use super::{HostInvocation, Result, Runtime, trial_https::TrialHttps};
use crate::worker;
use byte::{
    broker::Origin,
    modules::{Package, valid_name},
    storage::{ModuleAction, Storage},
};
use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
};

const HELP: &str = "Usage: byte module new NAME DIRECTORY SDK_CHECKOUT
       byte module check NAME WASM
       byte module try NAME WASM RIGHTS ARGS [ARGS ...]
       byte module try --allow-https ORIGIN WASM_SHA256 NAME WASM RIGHTS ARGS";

const HANDLER: &str = r#"use byte_sdk::advanced::{Context, Error};

pub fn handle(ctx: &mut Context<'_>) -> Result<(), Error> {
    let args = ctx.args();
    if args.is_empty() {
        let saved = ctx.record();
        ctx.reply(if saved.is_empty() { "No note saved." } else { saved });
    } else {
        ctx.reply(args);
        ctx.replace_record(args);
    }
    Ok(())
}
"#;

const MOCK: &str = r#"use byte_sdk::advanced::MockCtx;

fn main() {
    let written = MockCtx::run("Hello Byte", "", guest::handle).unwrap();
    assert_eq!(written.reply, "Hello Byte");
    let read = MockCtx::run("", &written.record, guest::handle).unwrap();
    assert_eq!(read.reply, "Hello Byte");
    assert!(read.record.is_empty());
    println!("Mock passed");
}
"#;

pub(in crate::cli) fn run(args: &[OsString]) -> Result<()> {
    match args {
        [cmd] if cmd == "help" => {
            println!("{HELP}");
            Ok(())
        }
        [cmd, name, dest, sdk] if cmd == "new" => {
            scaffold(name_arg(name)?, Path::new(dest), Path::new(sdk))
        }
        [cmd, name, file] if cmd == "check" => {
            let package = Package::for_local_trial(name_arg(name)?, Path::new(file), "none")?;
            runtime()?.block_on(worker::validate_module(&package))?;
            println!(
                "ABI {} manifest and exports verified for {}",
                package.abi(),
                package.name()
            );
            Ok(())
        }
        [cmd, flag, origin, sha, name, file, rights, input]
            if cmd == "try" && flag == "--allow-https" =>
        {
            let origin = Origin::parse_exact(origin.to_str().ok_or("expected an HTTPS origin")?)?;
            let (package, inputs) = trial_args(name, file, rights, std::slice::from_ref(input))?;
            if sha.to_str() != Some(package.wasm_digest().as_str()) {
                return Err("HTTPS approval does not match the Wasm SHA-256".into());
            }
            let grant = TrialHttps::new(origin, package.fingerprint());
            eprintln!(
                "Byte warning: the guest can send arguments or accessible data to the approved HTTPS origin."
            );
            runtime()?.block_on(trial(package, inputs, Some(grant), |reply| {
                println!("{reply}");
            }))
        }
        [cmd, name, file, rights, inputs @ ..] if cmd == "try" && !inputs.is_empty() => {
            let (package, inputs) = trial_args(name, file, rights, inputs)?;
            runtime()?.block_on(trial(package, inputs, None, |reply| {
                println!("{reply}");
            }))
        }
        _ => Err(HELP.into()),
    }
}

fn trial_args<'a>(
    name: &OsString,
    file: &OsString,
    rights: &OsString,
    inputs: &'a [OsString],
) -> Result<(Package, Vec<&'a str>)> {
    let rights = rights.to_str().ok_or("expected UTF-8 permissions")?;
    let inputs = inputs
        .iter()
        .map(|arg| arg.to_str().ok_or("expected UTF-8 arguments"))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if inputs
        .iter()
        .any(|value| value.len() > byte_protocol::abi::MAX_TEXT)
    {
        return Err("module input exceeds field size".into());
    }
    let package = Package::for_local_trial(name_arg(name)?, Path::new(file), rights)?;
    Ok((package, inputs))
}

fn name_arg(value: &OsString) -> Result<&str> {
    value
        .to_str()
        .filter(|name| valid_name(name))
        .ok_or_else(|| "invalid or reserved module name".into())
}

fn runtime() -> Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?)
}

fn scaffold(name: &str, dest: &Path, checkout: &Path) -> Result<()> {
    let parent = dest
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let parent = parent.canonicalize()?;
    let leaf = dest.file_name().ok_or("expected a new project directory")?;
    let sdk = checkout.join("crates/byte-sdk").canonicalize()?;
    if !sdk.join("Cargo.toml").is_file() {
        return Err("expected a Byte source checkout containing crates/byte-sdk".into());
    }
    let root = parent.join(leaf);
    let common = root
        .components()
        .zip(sdk.components())
        .take_while(|(a, b)| a == b)
        .count();
    let mut relative = PathBuf::new();
    for _ in root.components().skip(common) {
        relative.push("..");
    }
    for component in sdk.components().skip(common) {
        relative.push(component);
    }
    let path = relative
        .to_str()
        .filter(|p| !p.chars().any(char::is_control))
        .ok_or("SDK path must be printable UTF-8")?;
    let path = serde_json::to_string(if path.is_empty() { "." } else { path })?;
    let sdk_version = env!("CARGO_PKG_VERSION");
    let manifest = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition = "2024"
publish = false

[workspace]

[lib]
name = "guest"
crate-type = ["cdylib", "rlib"]

[dependencies]
byte-sdk = {{ path = {path}, version = "={sdk_version}" }}

[profile.release]
panic = "abort"
opt-level = "s"
strip = "debuginfo"
"#
    );
    let source = format!("{HANDLER}\nbyte_sdk::advanced_module!(\"{name}\", handle);\n");
    fs::create_dir(&root)?;
    fs::create_dir(root.join("src"))?;
    fs::create_dir(root.join("examples"))?;
    for (file, contents) in [
        ("Cargo.toml", manifest.as_str()),
        ("src/lib.rs", source.as_str()),
        ("examples/mock.rs", MOCK),
    ] {
        OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(root.join(file))?
            .write_all(contents.as_bytes())?;
    }
    println!("Created module {name}");
    Ok(())
}

pub(super) async fn trial(
    package: Package,
    inputs: Vec<&str>,
    mut grant: Option<TrialHttps>,
    mut emit: impl FnMut(&str),
) -> Result<()> {
    let directory = tempfile::tempdir()?;
    let data = directory.path().join("byte");
    Storage::init(&data)?;
    let db = Storage::open(&data)?;
    let name = package.name().to_owned();
    let digest = package.digest();
    db.trust_module(name.clone(), *package.publisher())?;
    let package = db.check_module_candidate(package)?;
    worker::validate_module(&package).await?;
    db.stage_module(package)?;
    db.manage_module(name.clone(), ModuleAction::Activate(digest))?;

    let mut runtime = Runtime::default();
    for (index, input) in inputs.into_iter().enumerate() {
        let call = db
            .local_module(name.clone())?
            .ok_or("trial module unavailable")?;
        let mut host = HostInvocation::new(
            &db,
            &mut runtime.operations,
            &mut runtime.history,
            &call,
            None,
        );
        host.https = grant
            .take()
            .map(|grant| (grant, call.package().fingerprint()));
        let result = runtime
            .workers
            .invoke(call.package(), input, call.readable_record(), &mut host)
            .await;
        match result {
            Ok((reply, record)) => {
                let draft = host.take_draft();
                if draft.is_some() {
                    host.finish(false).await;
                    return Err("module try does not run scheduled workflows".into());
                }
                db.complete_module_call(index as u64 + 1, call, record)?;
                host.finish(true).await;
                if !reply.is_empty() {
                    emit(&reply);
                }
            }
            Err(error) => {
                host.finish(false).await;
                return Err(error);
            }
        }
    }
    Ok(())
}
