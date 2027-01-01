use std::{env, fs, path::PathBuf};

fn main() {
    let dist = PathBuf::from("../../web/dist");
    println!("cargo:rerun-if-changed={}", dist.display());
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap());
    let files = [
        "auth/index.html",
        "miniapp/index.html",
        "assets/auth.js",
        "assets/miniapp.js",
        "assets/ui.js",
        "assets/ui.css",
    ];
    let mut assets = String::new();
    if dist.try_exists().expect("check web build output") {
        assert!(
            files.iter().all(|path| dist.join(path).is_file()),
            "incomplete web build output: run npm --prefix web run build"
        );
        for (index, path) in files.iter().enumerate() {
            let name = format!("byte-web-{index}");
            fs::copy(dist.join(path), out.join(&name)).unwrap();
            let kind = match path.rsplit('.').next() {
                Some("html") => "text/html; charset=utf-8",
                Some("css") => "text/css; charset=utf-8",
                _ => "text/javascript; charset=utf-8",
            };
            assets.push_str(&format!(
                "(\"/{path}\", \"{kind}\", include_bytes!(\"{name}\")),\n"
            ));
        }
        println!("cargo:rustc-env=BYTE_WEB_ASSETS=embedded");
    } else {
        println!("cargo:rustc-env=BYTE_WEB_ASSETS=missing");
    }
    fs::write(out.join("byte-web.rs"), format!("&[{assets}]")).unwrap();
}
