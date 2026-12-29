mod control;
mod gui;

use eframe::egui;

fn main() -> std::process::ExitCode {
    if let Err(error) = run() {
        eprintln!("Loopforge: {error}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

fn run() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let control = match args.as_slice() {
        [flag, format, mode, path] if flag == "--fx-plugin-worker" => {
            return loopforge::audio::effects::plugin_host::worker(
                format,
                mode,
                std::path::Path::new(path),
            );
        }
        [] => None,
        [flag, port] if flag == "--control" => Some(control::Control::bind(port.parse()?)?),
        [mode, command, address] if mode == "mcp" && command == "connect" => {
            return control::connect(address.parse()?);
        }
        [flag] if flag == "--help" || flag == "-h" => {
            println!(
                "Usage: loopforge [--control PORT]\n       loopforge mcp connect IPADDRESS:PORT"
            );
            return Ok(());
        }
        _ => {
            return Err(
                "Usage: loopforge [--control PORT] or loopforge mcp connect IPADDRESS:PORT".into(),
            );
        }
    };
    let artwork = gui::brand::logo()?;
    let icon = gui::brand::window_icon(&artwork);
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1280.0, 780.0])
            .with_min_inner_size([920.0, 480.0])
            .with_icon(icon),
        ..Default::default()
    };
    eframe::run_native(
        "Loopforge",
        options,
        Box::new(move |context| {
            let receiver = control.map(|control| control.start(context.egui_ctx.clone()));
            Ok(Box::new(gui::Window::new(
                &context.egui_ctx,
                receiver,
                artwork,
            )))
        }),
    )
    .map_err(|error| error.to_string().into())
}
