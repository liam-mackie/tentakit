mod agent;
mod app;
mod cli;
mod config;
mod history;
mod hotkey;
mod icons;
mod keys;
mod persist;
mod platform;
mod theme;
mod tray;
mod view;
mod widget;

fn main() {
    match cli::run() {
        Ok(cli::Action::LaunchUi) => {
            if let Err(err) = app::run() {
                eprintln!("error: failed to launch UI: {err}");
                std::process::exit(1);
            }
        }
        Ok(cli::Action::Done) => {}
        Err(err) => {
            eprintln!("error: {err:#}");
            std::process::exit(1);
        }
    }
}
