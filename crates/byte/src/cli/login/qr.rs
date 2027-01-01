use super::LoginUi;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use byte_telegram::auth::{
    LoginField,
    web::{Prompt as SignInPrompt, sign_in_qr},
};
use qrcode::{Color, QrCode};
use std::{
    env,
    io::{self, Write},
    os::fd::AsRawFd,
};
use zeroize::Zeroizing;

const ENTER: &str = "\x1b[?1049h\x1b[H\x1b[2J";
const LEAVE: &str = "\x1b[0m\x1b[H\x1b[2J\x1b[?1049l";
const INSTRUCTION: &str = "Scan with Telegram. Ctrl+C cancels.";

struct Screen<W: Write> {
    out: W,
    active: bool,
}

impl<W: Write> Screen<W> {
    fn show(&mut self, token: &[u8], cols: usize, rows: usize) -> Result<(), &'static str> {
        self.clear()?;
        let mut url = Zeroizing::new(String::from("tg://login?token="));
        URL_SAFE_NO_PAD.encode_string(token, &mut url);
        let code = QrCode::new(url.as_bytes()).map_err(|_| "could not encode Telegram QR")?;
        let cells = code.width() + 8;
        if cols <= cells.max(INSTRUCTION.len()) || rows <= cells.div_ceil(2) + 1 {
            return Err("terminal too small for QR login; enlarge it and try again");
        }
        let picture = render(&code);
        self.active = true;
        self.out
            .write_all(ENTER.as_bytes())
            .and_then(|_| writeln!(self.out, "{INSTRUCTION}\r"))
            .and_then(|_| self.out.write_all(picture.as_bytes()))
            .and_then(|_| self.out.flush())
            .map_err(|_| "could not draw the terminal QR")
    }

    fn clear(&mut self) -> Result<(), &'static str> {
        if self.active {
            self.out
                .write_all(LEAVE.as_bytes())
                .and_then(|_| self.out.flush())
                .map_err(|_| "could not clear the terminal QR")?;
            self.active = false;
        }
        Ok(())
    }
}

impl<W: Write> Drop for Screen<W> {
    fn drop(&mut self) {
        let _ = self.clear();
    }
}

fn render(code: &QrCode) -> Zeroizing<String> {
    // Explicit colors keep the four-module quiet zone light in either theme.
    const COLORS: [&str; 4] = [
        "\x1b[38;2;255;255;255;48;2;255;255;255m",
        "\x1b[38;2;0;0;0;48;2;255;255;255m",
        "\x1b[38;2;255;255;255;48;2;0;0;0m",
        "\x1b[38;2;0;0;0;48;2;0;0;0m",
    ];
    let cells = code.width() + 8;
    let dark = |x: usize, y: usize| {
        x >= 4 && y >= 4 && x < cells - 4 && y < cells - 4 && code[(x - 4, y - 4)] == Color::Dark
    };
    let mut image = Zeroizing::new(String::new());
    for y in (0..cells).step_by(2) {
        let mut previous = None;
        for x in 0..cells {
            let pair = usize::from(dark(x, y)) | (usize::from(dark(x, y + 1)) << 1);
            if previous != Some(pair) {
                image.push_str(COLORS[pair]);
                previous = Some(pair);
            }
            image.push('▀');
        }
        image.push_str("\x1b[0m\r\n");
    }
    image
}

fn size() -> Result<(usize, usize), &'static str> {
    let mut window = libc::winsize {
        ws_row: 0,
        ws_col: 0,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: TIOCGWINSZ writes a winsize to the supplied pointer.
    if unsafe { libc::ioctl(io::stderr().as_raw_fd(), libc::TIOCGWINSZ, &mut window) } != 0 {
        return Err("could not read terminal size");
    }
    Ok((window.ws_col.into(), window.ws_row.into()))
}

pub(super) fn check_terminal() -> Result<(), &'static str> {
    if env::var("TERM").map_or(true, |term| term.is_empty() || term == "dumb") {
        return Err("QR login requires an ANSI terminal with UTF-8 support");
    }
    // SAFETY: These calls only query the terminal and process group.
    let foreground = unsafe { libc::tcgetpgrp(io::stderr().as_raw_fd()) == libc::getpgrp() };
    if !foreground {
        return Err("QR login requires the foreground controlling terminal");
    }
    Ok(())
}

pub(super) fn login(
    ui: &LoginUi,
    previous: Option<&[u8]>,
    save: impl FnOnce(&[u8]) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let api_id = ui
        .ask(LoginField::ApiId)?
        .parse()
        .map_err(|_| "invalid API ID")?;
    let hash = ui.ask(LoginField::ApiHash)?;
    let mut screen = Screen {
        out: io::stderr(),
        active: false,
    };
    let result = sign_in_qr(
        api_id,
        hash,
        previous,
        async |prompt| {
            match prompt {
                SignInPrompt::Qr(token, _) => {
                    let (cols, rows) = size()?;
                    screen.show(token, cols, rows)?;
                }
                SignInPrompt::Field(field @ LoginField::Password(_), rejected) => {
                    screen.clear()?;
                    if rejected {
                        eprintln!("  Telegram rejected the 2FA password. Try again.");
                    }
                    return ui.ask(field);
                }
                SignInPrompt::QrRefresh | SignInPrompt::QrScanned | SignInPrompt::Saving => {
                    screen.clear()?
                }
                SignInPrompt::Field(_, _) => return Err("unexpected Telegram QR login prompt"),
            }
            Ok(Zeroizing::new(String::new()))
        },
        async {
            let _ = tokio::signal::ctrl_c().await;
        },
        save,
    );
    screen.clear()?;
    result.map_err(|failure| {
        if let Some(wait) = failure.wait {
            eprintln!(
                "  Telegram rate limit. Retry after {} seconds.",
                wait.as_secs()
            );
        }
        match failure.reason {
            "limit" => "Telegram rate limit reached",
            "api" => "invalid Telegram application credentials",
            "network" => "Telegram connection failed",
            "two_factor" => "Telegram rejected two-step verification",
            "unknown" => "Telegram QR sign-in failed",
            reason => reason,
        }
    })
}

#[cfg(all(test, byte_local_tests))]
#[path = "../../../tests/unit/terminal_qr.rs"]
mod tests;
