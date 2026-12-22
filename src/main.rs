use eframe::egui;
use imge::app::ImgeApp;
use imge::paths::parse_image_path;
#[cfg(target_os = "linux")]
use raw_window_handle::HasWindowHandle;
use std::time::Instant;

fn load_app_icon() -> Option<egui::IconData> {
    let icon_bytes = include_bytes!("../assets/icons/128x128.png");
    let image = image::load_from_memory(icon_bytes).ok()?;
    let rgba = image.to_rgba8();
    let (width, height) = rgba.dimensions();
    Some(egui::IconData {
        rgba: rgba.into_raw(),
        width,
        height,
    })
}

fn main() {
    let t_start = Instant::now();

    // Consume Freedesktop / XDG startup tokens immediately at launch
    #[cfg(target_os = "linux")]
    let startup_id = imge::startup_notify::take_startup_id();

    // File names are not necessarily valid UTF-8, which `args()` would panic on.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if args
        .iter()
        .any(|arg| arg == "--version" || arg == "-v" || arg == "-V")
    {
        println!("imge v{}", env!("CARGO_PKG_VERSION"));
        return;
    }

    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("imge - Fast, lightweight IrfanView-inspired image viewer and editor");
        println!("\nUsage: imge [OPTIONS] [FILE]");
        println!("\nArguments:");
        println!("  [FILE]  Path or file:// URI to an image to open");
        println!("\nOptions:");
        println!("  -h, --help     Print help");
        println!("  -v, --version  Print version");
        return;
    }

    let initial_path = args
        .iter()
        .skip(1)
        .find(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
        .map(parse_image_path);

    let do_profile = std::env::var("IMGE_PROFILE").is_ok();

    #[cfg(target_os = "macos")]
    imge::macos_open::install();

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1024.0, 720.0])
        .with_min_inner_size([400.0, 300.0])
        .with_title(format!("imge v{}", env!("CARGO_PKG_VERSION")))
        .with_app_id("imge")
        .with_active(true)
        .with_visible(true)
        .with_drag_and_drop(true);

    if let Some(icon) = load_app_icon() {
        viewport = viewport.with_icon(icon);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    if do_profile {
        eprintln!(
            "[profile] Options prepared: {:.2} ms",
            t_start.elapsed().as_secs_f64() * 1000.0
        );
    }

    let _ = eframe::run_native(
        "imge",
        native_options,
        Box::new(move |cc| {
            if do_profile {
                eprintln!(
                    "[profile] eframe cc created (GL context ready): {:.2} ms",
                    t_start.elapsed().as_secs_f64() * 1000.0
                );
            }
            // Signal startup notification completion and focus window
            #[cfg(target_os = "linux")]
            {
                let raw_handle = cc.window_handle().ok().map(|h| h.as_raw());
                imge::startup_notify::complete_startup(raw_handle, startup_id.as_deref());
            }
            #[cfg(target_os = "macos")]
            imge::macos_open::set_context(cc.egui_ctx.clone());

            let app = ImgeApp::new(initial_path, &cc.egui_ctx);
            if do_profile {
                eprintln!(
                    "[profile] ImgeApp::new finished: {:.2} ms",
                    t_start.elapsed().as_secs_f64() * 1000.0
                );
            }
            Ok(Box::new(app))
        }),
    );

    // Cleanly terminate process so lingering background worker threads
    // do not block process termination or trigger compositor unresponsive window warnings.
    std::process::exit(0);
}
