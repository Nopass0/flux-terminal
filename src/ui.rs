//! Native GPUI chrome, terminal viewport and user interaction.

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
const CHROME_HEIGHT: f32 = 138.0;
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
    palette_open: bool,
    search: Option<Search>,
    motion_key: usize,
    status: Option<String>,
    logged_frame: bool,
}

impl Workspace {
    /// Read optional theme settings and construct a window with no running shell.
    ///
    /// An absent configuration uses Carbon; invalid configuration offers the
    /// built-in theme and a visible status message rather than blocking startup.
    pub fn new(cx: &mut Context<Self>) -> Self {
        let theme_config = theme::config_path();
        let (theme, status) = match theme_config
            .as_deref()
            .filter(|p| p.exists())
            .map(theme::load)
        {
            Some(Ok(theme)) => (theme, None),
            Some(Err(error)) => (Theme::preset(0), Some(format!("Theme not loaded: {error}"))),
            None => (Theme::preset(0), None),
        };
        Self {
            focus: cx.focus_handle(),
            tabs: Vec::new(),
            active: 0,
            serial: 0,
            theme,
            palette: 0,
            theme_config,
            palette_open: false,
            search: None,
            motion_key: 0,
            status,
            logged_frame: false,
        }
    }

    /// Focus the terminal, start its first session, and monitor visible output.
    ///
    /// Polling backs off at idle; only new output or input invalidates the view.
    pub fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus);
        self.open_tab(Shell::Default, window, cx);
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
        tab.snapshot = Some(process.snapshot());
        tab.revision = Some(revision);
        cx.notify();
        true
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
        let panel_width = if self.palette_open && width > 900.0 {
            232.0
        } else {
            0.0
        };
        let columns = ((width - 51.0 - panel_width) / (self.theme.font_size * 0.607)).floor();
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
            if !self.tabs.is_empty() {
                self.active = (self.active + 1) % self.tabs.len();
            }
            self.motion_key += 1;
            cx.notify();
        } else if ctrl && mods.shift && matches!(key, "t" | "w" | "v" | "c" | "f" | "p") {
            match key {
                "t" => self.open_tab(Shell::Default, window, cx),
                "w" => self.close_tab(cx),
                "v" => self.paste(cx),
                "c" => self.copy_view(cx),
                "f" => {
                    self.search = Some(Search {
                        query: String::new(),
                    });
                    cx.notify();
                }
                "p" => {
                    self.palette_open = !self.palette_open;
                    cx.notify();
                }
                _ => {}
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
        let motion = self.theme.motion;
        self.palette = index;
        self.theme = Theme::preset(index);
        self.theme.motion = motion;
        self.motion_key += 1;
        self.status = Some(format!("{} theme", self.theme.name));
        cx.notify();
    }

    /// Re-read the custom theme; malformed input does not replace the last good color set.
    fn reload_theme(&mut self, cx: &mut Context<Self>) {
        self.status = Some(match self.theme_config.as_deref() {
            Some(path) => match theme::load(path) {
                Ok(theme) => {
                    self.theme = theme;
                    self.motion_key += 1;
                    "Custom theme reloaded".into()
                }
                Err(error) => format!("Theme unchanged: {error}"),
            },
            None => "No theme path; set FLUX_TERMINAL_CONFIG".into(),
        });
        cx.notify();
    }

    /// Build the draggable Windows-friendly title area and caption buttons.
    fn chrome(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let icon = if window.is_maximized() { "❐" } else { "□" };
        div()
            .flex()
            .items_center()
            .h(px(36.))
            .flex_shrink_0()
            .bg(rgb(theme.panel))
            .border_b_1()
            .border_color(rgb(theme.border))
            .px_3()
            .gap_2()
            .child(
                div()
                    .id("caption-drag")
                    .window_control_area(WindowControlArea::Drag)
                    .on_mouse_down(MouseButton::Left, |event, window, _| {
                        if event.click_count == 2 {
                            window.zoom_window();
                        } else {
                            window.start_window_move();
                        }
                    })
                    .flex()
                    .items_center()
                    .flex_1()
                    .h_full()
                    .gap_3()
                    .child(
                        div()
                            .flex()
                            .size(px(20.))
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .bg(rgb(theme.accent))
                            .text_color(rgb(theme.background))
                            .font_weight(gpui::FontWeight::BOLD)
                            .child("›_"),
                    )
                    .child(
                        div()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_size(px(14.))
                            .child("Flux Terminal"),
                    )
                    .child(
                        div()
                            .text_size(px(10.))
                            .text_color(rgb(theme.muted))
                            .child("  /  Native workspace"),
                    ),
            )
            .child(
                button("caption-min", "–", theme).on_click(|_, window, _| window.minimize_window()),
            )
            .child(button("caption-max", icon, theme).on_click(|_, window, _| window.zoom_window()))
            .child(
                button("caption-close", "×", theme)
                    .on_click(cx.listener(|_, _, window, _| window.remove_window())),
            )
    }

    /// Build keyboard-accessible tabs and quick actions around the terminal.
    fn toolbar(&self, cx: &Context<Self>) -> impl IntoElement {
        let t = self.theme;
        let toggles = div()
            .flex()
            .items_center()
            .gap_2()
            .flex_shrink_0()
            .child(
                button("search", "Find", t).on_click(cx.listener(|this, _, _, cx| {
                    this.search = this.search.is_none().then(|| Search {
                        query: String::new(),
                    });
                    cx.notify();
                })),
            )
            .child(button("palette", "◈  Appearance", t).on_click(cx.listener(
                |this, _, _, cx| {
                    this.palette_open = !this.palette_open;
                    cx.notify();
                },
            )));
        div()
            .flex()
            .items_center()
            .justify_between()
            .h(px(38.))
            .flex_shrink_0()
            .px_3()
            .gap_2()
            .child(
                div()
                    .flex()
                    .items_center()
                    .flex_1()
                    .overflow_hidden()
                    .gap_2()
                    .children(self.tabs.iter().enumerate().map(|(index, tab)| {
                        let active = self.active == index;
                        let label = format!("{:02}  {}", tab.id + 1, shell_label(tab.shell));
                        button(("tab", tab.id), label, t)
                            .bg(rgb(if active { t.panel } else { t.background }))
                            .text_color(rgb(if active { t.accent } else { t.muted }))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.active = index;
                                this.motion_key += 1;
                                window.focus(&this.focus);
                                cx.notify();
                            }))
                    }))
                    .child(button("new", "+", t).on_click(
                        cx.listener(|this, _, window, cx| {
                            this.open_tab(Shell::Default, window, cx)
                        }),
                    ))
                    .child(
                        button("close-tab", "×", t)
                            .on_click(cx.listener(|this, _, _, cx| this.close_tab(cx))),
                    ),
            )
            .child(toggles)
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

    /// Build a scrollable appearance panel with preset previews and shell options.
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
                    cx.notify();
                })),
            )
            .child(
                button("reload", "Reload theme.toml", t)
                    .on_click(cx.listener(|this, _, _, cx| this.reload_theme(cx))),
            )
            .child(section("NEW SESSION", "Choose a shell", t))
            .child(
                button(
                    "shell-choice",
                    if cfg!(windows) {
                        "Command Prompt"
                    } else {
                        "Bash"
                    },
                    t,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    this.open_tab(
                        if cfg!(windows) {
                            Shell::CommandPrompt
                        } else {
                            Shell::Bash
                        },
                        window,
                        cx,
                    )
                })),
            )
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
                .font_family(if cfg!(windows) {
                    "Consolas"
                } else {
                    "DejaVu Sans Mono"
                })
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
        let narrow = f32::from(window.viewport_size().width) <= 900.0;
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
                Some(tab) if tab.terminal.is_none() => "STARTING SHELL".into(),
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
            .child(self.terminal(cx))
            .when(self.palette_open && !narrow, |view| {
                view.child(self.palette(cx))
            });
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(t.background))
            .text_color(rgb(t.foreground))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .child(self.chrome(window, cx))
            .child(rail)
            .child(self.toolbar(cx))
            .children(self.search_bar(cx))
            .child(if self.palette_open && narrow {
                div()
                    .flex_1()
                    .min_h_0()
                    .mx_3()
                    .flex()
                    .justify_center()
                    .child(self.palette(cx))
                    .into_any_element()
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
                    .child("FLUX    /    01"),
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
