//! Flux Terminal's native desktop entry point.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod icons;
mod input;
mod preferences;
pub use flux_terminal::terminal;
mod theme;
mod ui;

use gpui::{
    App, AppContext as _, Application, Bounds, TitlebarOptions, WindowBounds, WindowDecorations,
    WindowOptions, px, size,
};

/// Optional terminal diagnostics on stderr, without logging session output.
struct Diagnostics;

static DIAGNOSTICS: Diagnostics = Diagnostics;

impl log::Log for Diagnostics {
    /// Accept messages at debug severity and higher.
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Debug
    }
    /// Write one framework or startup diagnostic to stderr.
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            eprintln!(
                "[{}] {}: {}",
                record.level(),
                record.target(),
                record.args()
            );
        }
    }
    /// There is no dedicated buffer to flush.
    fn flush(&self) {}
}

/// Initialize GPUI, open the native window, and start the first shell asynchronously.
///
/// No arguments are required. When shell startup fails, the window shows the
/// error and lets the user start another session.
fn main() {
    if std::env::var_os("FLUX_DIAGNOSTICS").is_some() && log::set_logger(&DIAGNOSTICS).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
    Application::new()
        .with_assets(icons::Icons)
        .run(|cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(1136.0), px(740.0)), cx);
            let options = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Flux Terminal".into()),
                    appears_transparent: true,
                    traffic_light_position: None,
                }),
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(720.0), px(460.0))),
                window_decorations: Some(WindowDecorations::Client),
                app_id: Some("org.flux.Terminal".to_string()),
                ..Default::default()
            };
            match cx.open_window(options, |window, cx| {
                window.set_window_title("Flux Terminal");
                let root = cx.new(|cx| ui::Workspace::new(cx));
                root.update(cx, |view, cx| view.start(window, cx));
                root
            }) {
                Ok(_) => {
                    eprintln!("Flux Terminal: window opened");
                    cx.activate(true);
                }
                Err(error) => {
                    eprintln!("Flux Terminal could not open a window: {error}");
                    cx.quit();
                }
            }
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
        });
}
