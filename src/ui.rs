//! Native GPUI chrome, terminal viewport and user interaction.

use crate::preferences::Preferences;
use crate::{
    input::{Input, terminal_input},
    terminal::{Shell, Snapshot, Terminal},
    theme::{self, Theme},
};
use gpui::{
    Animation, AnimationExt as _, ClipboardItem, Context, FocusHandle, KeyDownEvent, MouseButton,
    ScrollWheelEvent, SharedString, Window, WindowControlArea, div, ease_in_out, prelude::*, px,
    rgb,
};
use std::{path::PathBuf, time::Duration};

/// Keep accidental repeated shortcuts from spawning unlimited shell processes.
const MAX_TABS: usize = 8;
/// Minimum height reserved for a readable scrollback and prompt.
const CHROME_HEIGHT: f32 = 107.0;
/// Extra height reserved when the live Find field is present.
const FIND_HEIGHT: f32 = 34.0;

/// View state for one owned child process.
struct Tab {
    id: usize,
    shell: Shell,
    terminal: Option<Terminal>,
    snapshot: Option<Snapshot>,
    error: Option<String>,
    revision: Option<u64>,
    dimensions: Option<(u16, u16)>,
}

/// Search is an explicit UI mode and cannot send keys to the shell.
struct Search {
    query: String,
}

/// Root window state. Rendering and interaction stay on GPUI's UI executor.
pub struct Workspace {
    focus: FocusHandle,
    tabs: Vec<Tab>,
    active: usize,
    serial: usize,
    theme: Theme,
    palette: usize,
    theme_config: Option<PathBuf>,
    settings_open: bool,
    settings_selected: bool,
    prefs: Preferences,
    search: Option<Search>,
    motion_key: usize,
    status: Option<String>,
    logged_frame: bool,
    interface_font: SharedString,
    terminal_font: SharedString,
}

impl Workspace {
    /// Read optional theme settings and construct a window with no running shell.
    ///
    /// An absent configuration uses Carbon; invalid configuration offers the
    /// built-in theme and a visible status message rather than blocking startup.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let theme_config = theme::config_path();
        let (mut theme, mut status) = match theme_config
            .as_deref()
            .filter(|p| p.exists())
            .map(theme::load)
        {
            Some(Ok(theme)) => (theme, None),
            Some(Err(error)) => (Theme::preset(0), Some(format!("Theme not loaded: {error}"))),
            None => (Theme::preset(0), None),
        };
        let prefs = match Preferences::load() {
            Ok(prefs) => prefs,
            Err(error) => {
                status = Some(format!("Settings not loaded: {error}"));
                Preferences::default()
            }
        };
        if let Some(index) = prefs.preset {
            theme = Theme::preset(index);
        }
        if let Some(motion) = prefs.motion {
            theme.motion = motion;
        }
        if let Some(size) = prefs.font_size {
            theme.font_size = size;
        }
        let palette = match theme.name {
            "Violet" => 1,
            "Glacier" => 2,
            _ => 0,
        };
        Self {
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            serial: 0,
            theme,
            palette,
            theme_config,
            settings_open: false,
            settings_selected: false,
            prefs,
            search: None,
            motion_key: 0,
            status,
            logged_frame: false,
            interface_font: "sans-serif".into(),
            terminal_font: "monospace".into(),
        }
    }

    /// Focus the terminal, start its first session, and monitor visible output.
    ///
    /// Polling backs off at idle; only new output or input invalidates the view.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let installed = window.text_system().all_font_names();
        self.interface_font = choose_font(
            &installed,
            &["Inter", "Segoe UI Variable Text", "Segoe UI", "DejaVu Sans"],
            "sans-serif",
        );
        self.terminal_font = choose_font(
            &installed,
            &[
                "Cascadia Mono",
                "JetBrains Mono",
                "Consolas",
                "DejaVu Sans Mono",
            ],
            "monospace",
        );
        window.focus(&self.focus);
        self.open_default(window, cx);
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let mut interval = 16;
            loop {
                bg.timer(Duration::from_millis(interval)).await;
                match this.update(cx, |view, cx| view.refresh(cx)) {
                    Ok(true) => interval = 16,
                    Ok(false) => interval = (interval + 12).min(85),
                    Err(_) => break,
                }
            }
        })
        .detach();
    }

    /// Refresh only the selected session when the parser revision changes.
    fn refresh(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(tab) = self.tabs.get_mut(self.active) else {
            return false;
        };
        let Some(process) = tab.terminal.as_ref() else {
            return false;
        };
        let revision = process.revision();
        if tab.revision == Some(revision) {
            return false;
        }
        let snapshot = process.snapshot();
        if tab
            .snapshot
            .as_ref()
            .is_none_or(|old| old.lines.iter().all(|line| line.is_empty()))
            && snapshot.lines.iter().any(|line| !line.is_empty())
        {
            log::debug!("PTY tab {} posted its first visible text", tab.id + 1);
        }
        tab.snapshot = Some(snapshot);
        tab.revision = Some(revision);
        cx.notify();
        true
    }

    /// Open a fresh terminal using the saved default shell for this platform.
    fn open_default(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shell = match self.prefs.shell.as_deref() {
            Some("cmd") if cfg!(windows) => Shell::CommandPrompt,
            Some("powershell") if cfg!(windows) => Shell::PowerShell,
            Some("bash") if !cfg!(windows) => Shell::Bash,
            _ => Shell::Default,
        };
        self.open_tab(shell, window, cx);
    }

    /// Select the Settings tab without creating or closing a shell.
    fn open_settings(&mut self, cx: &mut Context<Self>) {
        log::debug!("settings tab opened");
        self.settings_open = true;
        self.settings_selected = true;
        self.search = None;
        cx.notify();
    }

    /// Close only the Settings tab and return to the selected shell.
    fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_open = false;
        self.settings_selected = false;
        cx.notify();
    }

    /// Persist view preferences or display a recoverable write error.
    fn save_preferences(&mut self, cx: &mut Context<Self>) {
        if let Err(error) = self.prefs.save() {
            self.status = Some(format!("Settings not saved: {error}"));
        }
        cx.notify();
    }

    /// Start a separate PTY in the requested shell without blocking window drawing.
    fn open_tab(&mut self, shell: Shell, window: &mut Window, cx: &mut Context<Self>) {
        if self.tabs.len() == MAX_TABS {
            self.status = Some(format!("Up to {MAX_TABS} simultaneous sessions"));
            cx.notify();
            return;
        }
        let (rows, columns) = self.grid(window);
        let id = self.serial;
        self.serial += 1;
        self.active = self.tabs.len();
        self.settings_selected = false;
        self.tabs.push(Tab {
            id,
            shell,
            terminal: None,
            snapshot: None,
            error: None,
            revision: None,
            dimensions: None,
        });
        self.status = None;
        self.motion_key += 1;
        let bg = cx.background_executor().spawn(async move {
            if matches!(shell, Shell::Default) {
                Terminal::spawn(rows, columns)
            } else {
                Terminal::spawn_shell(shell, rows, columns)
            }
        });
        cx.spawn(async move |this, cx| {
            let result = bg.await;
            let _ = this.update(cx, |view, cx| {
                if let Some(tab) = view.tabs.iter_mut().find(|t| t.id == id) {
                    match result {
                        Ok(process) => {
                            tab.terminal = Some(process);
                            tab.dimensions = Some((rows, columns));
                        }
                        Err(error) => tab.error = Some(error.to_string()),
                    }
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    /// Drop the active tab, releasing its child. Keep the workspace open when empty.
    fn close_tab(&mut self, cx: &mut Context<Self>) {
        if self.active < self.tabs.len() {
            self.tabs.remove(self.active);
        }
        self.active = self.active.min(self.tabs.len().saturating_sub(1));
        self.motion_key += 1;
        cx.notify();
    }

    /// Derive conservative rows and columns from viewport and font metrics.
    fn grid(&self, window: &Window) -> (u16, u16) {
        let dims = window.viewport_size();
        let (width, height) = (f32::from(dims.width), f32::from(dims.height));
        let columns = ((width - 51.0) / (self.theme.font_size * 0.607)).floor();
        let finder_height = if self.search.is_some() {
            FIND_HEIGHT
        } else {
            0.0
        };
        let rows =
            ((height - CHROME_HEIGHT - finder_height) / (self.theme.font_size + 5.0)).floor();
        (
            rows.clamp(8.0, 160.0) as u16,
            columns.clamp(24.0, 300.0) as u16,
        )
    }

    /// Update the active PTY's dimensions only when rounded grid size changes.
    fn synchronize_size(&mut self, window: &Window) {
        let grid = self.grid(window);
        if let Some(tab) = self.tabs.get_mut(self.active)
            && tab.dimensions != Some(grid)
            && let Some(process) = tab.terminal.as_ref()
            && process.resize(grid.0, grid.1).is_ok()
        {
            tab.dimensions = Some(grid);
        }
    }

    /// Scroll away from live output, clamping to the retained parser history.
    fn scroll(&mut self, lines: i32, cx: &mut Context<Self>) {
        if let Some(process) = self.tabs.get(self.active).and_then(|t| t.terminal.as_ref()) {
            let current = process.scrollback_position();
            process.scrollback(current.saturating_add_signed(lines as isize));
            self.refresh(cx);
        }
    }

    /// Copy plain text from visible terminal rows, never control codes.
    fn copy_view(&mut self, cx: &mut Context<Self>) {
        if let Some(snapshot) = self.tabs.get(self.active).and_then(|t| t.snapshot.as_ref()) {
            let text = snapshot
                .lines
                .iter()
                .map(|line| line.trim_end())
                .collect::<Vec<_>>()
                .join("\n");
            cx.write_to_clipboard(ClipboardItem::new_string(text.trim_end().to_string()));
            self.status = Some("Visible output copied".to_string());
            cx.notify();
        }
    }

    /// Paste clipboard text through the terminal core's safety validation.
    fn paste(&mut self, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|entry| entry.text())
            && let Some(process) = self.tabs.get(self.active).and_then(|t| t.terminal.as_ref())
        {
            self.status = process
                .paste(&text)
                .err()
                .map(|e| format!("Paste blocked: {e}"));
            cx.notify();
        }
    }

    /// Route global workspace shortcuts first, search second, then shell keys.
    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        let mods = &k.modifiers;
        let key = k.key.as_str();
        let ctrl = mods.control && !mods.alt && !mods.platform;
        if ctrl && !mods.shift && key == "tab" {
            if self.settings_selected && !self.tabs.is_empty() {
                self.settings_selected = false;
                self.active = 0;
            } else if self.settings_open && self.active + 1 >= self.tabs.len() {
                self.settings_selected = true;
            } else if !self.tabs.is_empty() {
                self.active = (self.active + 1) % self.tabs.len();
            }
            self.motion_key += 1;
            cx.notify();
        } else if ctrl && mods.shift && matches!(key, "t" | "w" | "v" | "c" | "f" | "p") {
            match key {
                "t" => self.open_default(window, cx),
                "w" if self.settings_selected => self.close_settings(cx),
                "w" => self.close_tab(cx),
                "v" => self.paste(cx),
                "c" => self.copy_view(cx),
                "f" => {
                    self.settings_selected = false;
                    self.search = Some(Search {
                        query: String::new(),
                    });
                    cx.notify();
                }
                "p" => self.open_settings(cx),
                _ => {}
            }
        } else if self.settings_selected {
            if key == "escape" {
                self.settings_selected = false;
                cx.notify();
            }
        } else if let Some(search) = self.search.as_mut() {
            match key {
                "escape" => self.search = None,
                "backspace" => {
                    search.query.pop();
                }
                _ if !ctrl => {
                    if let Some(text) = k
                        .key_char
                        .as_deref()
                        .or_else(|| (key.chars().count() == 1).then_some(key))
                    {
                        for c in text
                            .chars()
                            .filter(|c| !c.is_control())
                            .take(64usize.saturating_sub(search.query.chars().count()))
                        {
                            search.query.push(c);
                        }
                    }
                }
                _ => {}
            }
            cx.notify();
        } else if mods.shift && !mods.control && matches!(key, "pageup" | "pagedown") {
            self.scroll(if key == "pageup" { 15 } else { -15 }, cx);
        } else if let Some(input) = terminal_input(k)
            && let Some(process) = self.tabs.get(self.active).and_then(|t| t.terminal.as_ref())
        {
            process.scrollback(0);
            let result = match input {
                Input::Bytes(data) => process.write(&data),
                Input::Navigate(key) => process.navigate(key),
            };
            if let Err(error) = result {
                self.status = Some(error.to_string());
                cx.notify();
            }
        } else {
            return;
        }
        cx.stop_propagation();
    }

    /// Convert physical wheel movement into at most a dozen lines per event.
    fn wheel(&mut self, event: &ScrollWheelEvent, cx: &mut Context<Self>) {
        let delta = f32::from(event.delta.pixel_delta(px(20.0)).y);
        if delta != 0.0 {
            self.scroll((delta / 20.0).round().clamp(-12.0, 12.0) as i32, cx);
        }
    }

    /// Apply a bundled palette and schedule one short state transition.
    fn apply_palette(&mut self, index: usize, cx: &mut Context<Self>) {
        let (motion, font_size) = (self.theme.motion, self.theme.font_size);
        self.palette = index;
        self.prefs.preset = Some(index);
        self.theme = Theme::preset(index);
        self.theme.motion = motion;
        self.theme.font_size = font_size;
        self.motion_key += 1;
        self.status = Some(format!("{} theme", self.theme.name));
        self.save_preferences(cx);
    }

    /// Re-read the custom theme; malformed input does not replace the last good color set.
    fn reload_theme(&mut self, cx: &mut Context<Self>) {
        self.status = Some(match self.theme_config.as_deref() {
            Some(path) => match theme::load(path) {
                Ok(theme) => {
                    self.theme = theme;
                    self.prefs.preset = None;
                    if let Some(motion) = self.prefs.motion {
                        self.theme.motion = motion;
                    }
                    if let Some(size) = self.prefs.font_size {
                        self.theme.font_size = size;
                    }
                    self.palette = match self.theme.name {
                        "Violet" => 1,
                        "Glacier" => 2,
                        _ => 0,
                    };
                    self.motion_key += 1;
                    "Custom theme reloaded".into()
                }
                Err(error) => format!("Theme unchanged: {error}"),
            },
            None => "No theme path; set FLUX_TERMINAL_CONFIG".into(),
        });
        self.save_preferences(cx);
    }

    /// Build a unified title bar: tabs, a drag-only spacer, and small controls.
    ///
    /// The native title remains set for the task switcher, but it is not drawn.
    /// Tab controls stay separate from the native draggable hit area.
    fn chrome(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let maximize_icon = if window.is_maximized() {
            "icons/restore.svg"
        } else {
            "icons/maximize.svg"
        };
        div()
            .flex()
            .items_center()
            .h(px(42.))
            .flex_shrink_0()
            .bg(rgb(t.panel))
            .px_2()
            .gap_2()
            .child(
                div()
                    .id("caption-tabs")
                    .flex()
                    .items_center()
                    .gap_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .max_w(px(
                        (f32::from(window.viewport_size().width) - 295.).max(180.)
                    ))
                    .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                        let active = !self.settings_selected && self.active == index;
                        div()
                            .id(("tab", tab.id))
                            .flex()
                            .items_center()
                            .gap_2()
                            .h(px(28.))
                            .px_2()
                            .rounded(px(7.))
                            .flex_shrink_0()
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(rgb(if active { t.foreground } else { t.muted }))
                            .bg(rgb(if active { t.background } else { t.panel }))
                            .hover(move |style| style.bg(rgb(t.border)))
                            .child(frame_icon(
                                "icons/terminal.svg",
                                if active { t.accent } else { t.muted },
                            ))
                            .child(format!("{} {}", shell_label(tab.shell), tab.id + 1))
                            .when(active, |view| {
                                view.child(
                                    icon_button(("tab-close", tab.id), "icons/close.svg", t)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_tab(cx);
                                        })),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.active = index;
                                this.settings_selected = false;
                                this.motion_key += 1;
                                window.focus(&this.focus);
                                cx.notify();
                            }))
                    }))
                    .when(self.settings_open, |view| {
                        view.child(
                            button("settings-tab", "Settings", t)
                                .flex_shrink_0()
                                .bg(rgb(if self.settings_selected {
                                    t.background
                                } else {
                                    t.panel
                                }))
                                .child(
                                    icon_button("settings-tab-close", "icons/close.svg", t)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            cx.stop_propagation();
                                            this.close_settings(cx);
                                        })),
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
                        )
                    }),
            )
            .child(
                icon_button("new", "icons/plus.svg", t)
                    .on_click(cx.listener(|this, _, window, cx| this.open_default(window, cx))),
            )
            .child(
                div()
                    .id("caption-drag")
                    .window_control_area(WindowControlArea::Drag)
                    .flex_1()
                    .min_w(px(12.))
                    .h_full()
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                        } else {
                            window.start_window_move();
                        }
                    }),
            )
            .child(
                icon_button("search", "icons/search.svg", t).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.settings_selected = false;
                        this.search = this.search.is_none().then(|| Search {
                            query: String::new(),
                        });
                        cx.notify();
                    },
                )),
            )
            .child(
                icon_button("settings", "icons/settings.svg", t)
                    .on_click(cx.listener(|this, _, _, cx| this.open_settings(cx))),
            )
            .child(div().h(px(14.)).w(px(1.)).bg(rgb(t.border)))
            .child(
                icon_button("caption-min", "icons/minimize.svg", t)
                    .on_click(|_, window, _| window.minimize_window()),
            )
            .child(
                icon_button("caption-max", maximize_icon, t)
                    .on_click(|_, window, _| window.zoom_window()),
            )
            .child(
                icon_button("caption-close", "icons/close.svg", t)
                    .on_click(|_, window, _| window.remove_window()),
            )
    }

    /// Build an optional live, keyboard-driven search strip for the visible viewport.
    fn search_bar(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let search = self.search.as_ref()?;
        let t = self.theme;
        let query = search.query.to_lowercase();
        let hits = self
            .tabs
            .get(self.active)
            .and_then(|tab| tab.snapshot.as_ref())
            .map_or(0, |snap| {
                snap.lines
                    .iter()
                    .filter(|line| !query.is_empty() && line.to_lowercase().contains(&query))
                    .count()
            });
        Some(
            div()
                .flex()
                .gap_3()
                .items_center()
                .justify_between()
                .mx_3()
                .mb_2()
                .px_3()
                .h(px(26.))
                .flex_shrink_0()
                .rounded(px(6.))
                .border_1()
                .border_color(rgb(t.border))
                .bg(rgb(t.panel))
                .child(div().text_size(px(12.)).text_color(rgb(t.accent)).child(
                    if search.query.is_empty() {
                        "Find in visible output…".into()
                    } else {
                        search.query.clone()
                    },
                ))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .text_size(px(11.))
                        .text_color(rgb(t.muted))
                        .child(format!("{hits} matching rows"))
                        .child(button("close-find", "Esc", t).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.search = None;
                                cx.notify();
                            },
                        ))),
                ),
        )
    }

    /// Build the appearance card with palette previews, motion and theme reload.
    fn palette(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = self.theme;
        div()
            .id("settings-panel")
            .w(px(220.))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap_3()
            .overflow_y_scroll()
            .p_4()
            .bg(rgb(t.panel))
            .rounded(px(8.))
            .child(section("APPEARANCE", "Tune the workspace", t))
            .children((0..3).map(|index| {
                let value = Theme::preset(index);
                button(("palette-option", index), value.name, t)
                    .justify_between()
                    .bg(rgb(value.background))
                    .text_color(rgb(value.foreground))
                    .border_1()
                    .border_color(rgb(if index == self.palette {
                        value.accent
                    } else {
                        value.border
                    }))
                    .child(div().size(px(12.)).rounded_full().bg(rgb(value.accent)))
                    .on_click(cx.listener(move |this, _, _, cx| this.apply_palette(index, cx)))
            }))
            .child(
                button(
                    "motion",
                    if t.motion {
                        "Motion  ·  On"
                    } else {
                        "Motion  ·  Off"
                    },
                    t,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.theme.motion = !this.theme.motion;
                    this.prefs.motion = Some(this.theme.motion);
                    this.save_preferences(cx);
                })),
            )
            .child(
                button("reload", "Reload theme.toml", t)
                    .on_click(cx.listener(|this, _, _, cx| this.reload_theme(cx))),
            )
    }

    /// Render the independent settings tab: real appearance, text and shell controls.
    fn settings_view(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let profiles = if cfg!(windows) {
            [("default", "PowerShell"), ("cmd", "Command Prompt")]
        } else {
            [("default", "Login shell"), ("bash", "Bash")]
        };
        div().id("settings-view").flex_1().min_h_0().overflow_y_scroll()
            .child(div().flex().flex_col().p_5().gap_4()
                .child(div().flex().flex_col().gap_1()
                    .child(div().text_size(px(10.)).text_color(rgb(t.accent)).child("WORKSPACE / PREFERENCES"))
                    .child(div().text_size(px(23.)).font_weight(gpui::FontWeight::SEMIBOLD).child("Settings"))
                    .child(div().text_size(px(12.)).text_color(rgb(t.muted)).child("Make the terminal yours. Shell profiles stay untouched.")))
                .child(div().flex().flex_wrap().gap_3()
                    .child(self.palette(cx))
                    .child(settings_card(t)
                        .child(section("TEXT", "Terminal type", t))
                        .child(div().text_size(px(12.)).text_color(rgb(t.muted)).child(self.terminal_font.clone()))
                        .child(div().flex().items_center().gap_2()
                            .child(button("smaller-text", "−", t).on_click(cx.listener(|this, _, _, cx| this.adjust_font(-1., cx))))
                            .child(format!("{:.0} px", t.font_size))
                            .child(button("larger-text", "+", t).on_click(cx.listener(|this, _, _, cx| this.adjust_font(1., cx)))))
                        .child(div().text_size(px(11.)).text_color(rgb(t.muted)).child("Applies to every terminal tab.")))
                    .child(settings_card(t)
                        .child(section("SESSION", "Default shell", t))
                        .children(profiles.into_iter().enumerate().map(|(index, (id, label))| {
                            let selected = self.prefs.shell.as_deref().unwrap_or("default") == id;
                            button(("profile", index), label, t).justify_between()
                                .bg(rgb(if selected { t.border } else { t.panel }))
                                .child(if selected { "Selected" } else { "Select" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.prefs.shell = Some(id.into());
                                    this.save_preferences(cx);
                                }))
                        }))
                        .child(button("open-configured-profile", "Open a new terminal", t)
                            .on_click(cx.listener(|this, _, window, cx| this.open_default(window, cx))))
                        .child(div().text_size(px(11.)).text_color(rgb(t.muted)).child("Existing sessions keep running."))))
                .child(div().text_size(px(11.)).text_color(rgb(t.muted))
                    .child("Ctrl+Shift+T  New tab    /    Ctrl+Shift+F  Find    /    Ctrl+Shift+P  Settings")))
    }

    /// Adjust terminal glyph size within the supported range and write the override.
    fn adjust_font(&mut self, delta: f32, cx: &mut Context<Self>) {
        self.theme.font_size = (self.theme.font_size + delta).clamp(10., 22.);
        self.prefs.font_size = Some(self.theme.font_size);
        self.save_preferences(cx);
    }

    /// Draw a bounded snapshot as color runs rather than one element per cell.
    fn terminal(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let tab = self.tabs.get(self.active);
        let snapshot = tab.and_then(|v| v.snapshot.as_ref());
        let has_error = tab.and_then(|v| v.error.as_ref()).is_some();
        let mut viewport = div()
            .id("viewport")
            .relative()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .bg(rgb(t.terminal))
            .rounded(px(7.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, _| window.focus(&this.focus)),
            )
            .on_scroll_wheel(cx.listener(|this, event, _, cx| this.wheel(event, cx)));
        if let Some(snap) = snapshot {
            let query = self
                .search
                .as_ref()
                .map(|v| v.query.to_lowercase())
                .filter(|v| !v.is_empty());
            let rows = snap.styled.iter().enumerate().map(|(row, spans)| {
                let matching = query.as_ref().is_some_and(|q| {
                    snap.lines
                        .get(row)
                        .is_some_and(|r| r.to_lowercase().contains(q))
                });
                div()
                    .flex()
                    .h(px(t.font_size + 5.))
                    .flex_shrink_0()
                    .items_center()
                    .when(matching, |v| v.bg(rgb(t.border)))
                    .children(spans.iter().filter(|run| !run.text.is_empty()).map(|run| {
                        div()
                            .flex_shrink_0()
                            .whitespace_nowrap()
                            .text_color(rgb(run.fg.map_or(t.foreground, rgb_array)))
                            .when_some(run.bg, |v, bg| v.bg(rgb(rgb_array(bg))))
                            .when(run.bold, |v| v.font_weight(gpui::FontWeight::BOLD))
                            .child(run.text.clone())
                    }))
            });
            let mut grid = div()
                .relative()
                .overflow_hidden()
                .pt_2()
                .flex()
                .flex_col()
                .flex_1()
                .font_family(self.terminal_font.clone())
                .text_size(px(t.font_size))
                .line_height(px(t.font_size + 5.))
                .children(rows);
            let viewing_history = tab
                .and_then(|tab| tab.terminal.as_ref())
                .is_some_and(|p| p.scrollback_position() > 0);
            if snap.show_cursor && snap.running && !viewing_history {
                grid = grid.child(
                    div()
                        .absolute()
                        .left(px(f32::from(snap.cursor.1) * t.font_size * 0.603))
                        .top(px(8. + f32::from(snap.cursor.0) * (t.font_size + 5.)))
                        .h(px(t.font_size + 3.))
                        .w(px(2.))
                        .rounded(px(1.))
                        .bg(rgb(t.accent)),
                );
            }
            viewport = viewport.child(
                div()
                    .flex()
                    .flex_col()
                    .h_full()
                    .px_4()
                    .child(
                        div()
                            .h(px(26.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_between()
                            .text_size(px(10.))
                            .text_color(rgb(t.muted))
                            .border_b_1()
                            .border_color(rgb(t.border))
                            .child(if viewing_history {
                                "SCROLLBACK  /  TYPE TO RETURN"
                            } else {
                                "CONSOLE  /  LOCAL SESSION"
                            })
                            .child(if let Some(e) = &snap.error {
                                format!("Error: {e}")
                            } else if snap.running {
                                "●  CONNECTED".to_string()
                            } else {
                                "○  SESSION ENDED".to_string()
                            }),
                    )
                    .child(grid),
            );
        } else {
            let title = tab.and_then(|v| v.error.as_deref()).map_or_else(
                || {
                    if tab.is_some() {
                        "Opening a local shell"
                    } else {
                        "Ready for a new session"
                    }
                },
                |v| v,
            );
            let card = div()
                .flex()
                .flex_col()
                .items_center()
                .gap_3()
                .child(
                    div()
                        .text_size(px(28.))
                        .text_color(rgb(t.accent))
                        .child(if has_error { "!" } else { "›_" }),
                )
                .child(
                    div()
                        .text_size(px(18.))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(title.to_string()),
                )
                .child(
                    div()
                        .text_color(rgb(t.muted))
                        .text_size(px(12.))
                        .child("Native PTY  /  Ctrl+Shift+T for a new tab"),
                );
            viewport = viewport.child(
                div()
                    .size_full()
                    .flex()
                    .justify_center()
                    .items_center()
                    .child(if t.motion && tab.is_some() && !has_error {
                        card.with_animation(
                            ("startup", self.motion_key),
                            Animation::new(Duration::from_millis(850))
                                .repeat()
                                .with_easing(ease_in_out),
                            |v, frame| v.opacity(0.55 + 0.45 * (1.0 - (2.0 * frame - 1.0).abs())),
                        )
                        .into_any_element()
                    } else {
                        card.into_any_element()
                    }),
            );
        }
        viewport
    }
}

impl Render for Workspace {
    /// Compose window chrome, controls and the current terminal viewport.
    ///
    /// UI changes are immediate; only accent and startup indicators animate.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.logged_frame {
            log::debug!("first workspace frame built");
            self.logged_frame = true;
        }
        self.synchronize_size(window);
        let t = self.theme;
        let rail = div().h(px(1.)).flex_shrink_0().bg(rgb(t.accent));
        let rail = if t.motion {
            rail.with_animation(
                ("motion-rail", self.motion_key),
                Animation::new(Duration::from_millis(240)).with_easing(ease_in_out),
                |v, d| v.opacity(0.12 + d * 0.26),
            )
            .into_any_element()
        } else {
            rail.opacity(0.38).into_any_element()
        };
        let state = self
            .status
            .clone()
            .unwrap_or_else(|| match self.tabs.get(self.active) {
                None => "NO SESSION".into(),
                Some(tab) if tab.error.is_some() => "STARTUP FAILED".into(),
                Some(tab) if tab.snapshot.is_none() => "STARTING SHELL".into(),
                Some(tab) if tab.snapshot.as_ref().is_some_and(|s| !s.running) => {
                    "SESSION ENDED".into()
                }
                Some(_) => "LOCAL SESSION".into(),
            });
        let (rows, cols) = self.grid(window);
        let workspace = div()
            .min_h_0()
            .flex_1()
            .flex()
            .mx_3()
            .gap_3()
            .child(self.terminal(cx));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(t.background))
            .text_color(rgb(t.foreground))
            .font_family(self.interface_font.clone())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(self.chrome(window, cx))
            .child(rail)
            .children(self.search_bar(cx))
            .child(if self.settings_selected {
                self.settings_view(cx).into_any_element()
            } else {
                workspace.into_any_element()
            })
            .child(
                div()
                    .h(px(28.))
                    .flex_shrink_0()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .text_size(px(11.))
                    .text_color(rgb(t.muted))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().size(px(6.)).rounded_full().bg(rgb(t.accent)))
                            .child(state),
                    )
                    .child(format!("{cols} × {rows}    /    UTF-8    /    {}", t.name))
                    .child("PTY"),
            )
    }
}

/// Return a user-facing name for the actual command profile selection.
fn shell_label(shell: Shell) -> &'static str {
    match shell {
        Shell::Default if cfg!(windows) => "PowerShell",
        Shell::Default => "Shell",
        Shell::PowerShell => "PowerShell",
        Shell::CommandPrompt => "Command Prompt",
        Shell::Bash => "Bash",
    }
}

/// Construct a compact interactive control with theme-aware hover.
fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    t: Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(24.))
        .px_3()
        .gap_2()
        .rounded(px(7.))
        .text_size(px(12.))
        .cursor_pointer()
        .text_color(rgb(t.foreground))
        .hover(move |style| style.bg(rgb(t.border)))
        .child(label.into())
}

/// Render a muted eyebrow and a readable heading for settings groups.
fn section(eyebrow: &'static str, heading: &'static str, t: Theme) -> impl IntoElement {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(9.))
                .text_color(rgb(t.accent))
                .child(eyebrow),
        )
        .child(
            div()
                .text_size(px(14.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(heading),
        )
}

/// Pack one terminal color run's RGB bytes into GPUI's numeric color format.
fn rgb_array([r, g, b]: [u8; 3]) -> u32 {
    (u32::from(r) << 16) | (u32::from(g) << 8) | u32::from(b)
}

/// Pick the first installed family from preferred defaults without bundling fonts.
fn choose_font(
    installed: &[String],
    preferred: &[&'static str],
    fallback: &'static str,
) -> SharedString {
    preferred
        .iter()
        .find(|name| {
            installed
                .iter()
                .any(|value| value.eq_ignore_ascii_case(name))
        })
        .copied()
        .unwrap_or(fallback)
        .into()
}

/// Draw one consistent, recolored 14-pixel SVG glyph.
fn frame_icon(path: &'static str, color: u32) -> impl IntoElement {
    gpui::svg().size(px(14.)).path(path).text_color(rgb(color))
}

/// Create a 27-pixel hit target around a narrow title-bar glyph.
fn icon_button(
    id: impl Into<gpui::ElementId>,
    path: &'static str,
    t: Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .size(px(27.))
        .flex_shrink_0()
        .rounded(px(6.))
        .cursor_pointer()
        .hover(move |s| s.bg(rgb(t.border)))
        .child(frame_icon(path, t.muted))
}

/// Provide a quiet, responsive frame for one settings group.
fn settings_card(t: Theme) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .min_w(px(210.))
        .flex_1()
        .rounded(px(8.))
        .p_4()
        .bg(rgb(t.panel))
}
