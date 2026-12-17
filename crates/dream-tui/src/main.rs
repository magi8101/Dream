#![forbid(unsafe_code)]

fn main() -> Result<(), Box<dyn std::error::Error>> {
    dream_tui::cli::run_cli(std::env::args_os().skip(1))
}
