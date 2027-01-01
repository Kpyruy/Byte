mod cli;
mod helper;
mod web;
mod worker;

fn main() -> std::process::ExitCode {
    cli::run()
}
