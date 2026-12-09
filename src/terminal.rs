//! Native pseudo-terminal sessions with bounded input and scrollback.
//!
//! PTY I/O and child supervision run on dedicated threads. The UI only queues
//! commands and reads a bounded snapshot; it never reads from a shell process.

use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::fmt;
use std::io::{self, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;
use vt100::{Callbacks, Color, Parser, Screen};

const MAX_ROWS: u16 = 160;
const MAX_COLS: u16 = 320;
const SCROLLBACK_LINES: usize = 2_000;
const MAX_INPUT: usize = 16 * 1024;
const QUEUE_DEPTH: usize = 32;

// This fixed script runs inside only the new PowerShell session. The user's
// profile (and therefore their prompt definition) still loads normally.
const POWERSHELL_SESSION_INIT: &str = r#"
try {
    [Console]::InputEncoding = [System.Text.UTF8Encoding]::new($false)
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false)
    $global:OutputEncoding = [Console]::OutputEncoding
} catch {}
try {
    if (-not (Get-Module -Name PSReadLine)) {
        Import-Module -Name PSReadLine -ErrorAction Stop
    }
    Set-PSReadLineKeyHandler -Chord Tab -Function MenuComplete -ErrorAction Stop
    Set-PSReadLineKeyHandler -Chord UpArrow -Function PreviousHistory -ErrorAction Stop
    Set-PSReadLineKeyHandler -Chord DownArrow -Function NextHistory -ErrorAction Stop
} catch {}
"#;

/// The local program to start in a new terminal tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Shell {
    /// Windows PowerShell or the Unix account's `SHELL`, falling back to `/bin/sh`.
    #[default]
    Default,
    /// Windows PowerShell on Windows; `pwsh` when installed elsewhere.
    PowerShell,
    /// Windows Command Prompt. Not available on Unix.
    CommandPrompt,
    /// Bash, selected explicitly; it must be installed locally.
    Bash,
}

/// Why a terminal session or request could not proceed.
#[derive(Debug, PartialEq, Eq)]
pub enum TerminalError {
    /// The requested grid is empty or above the hard limits.
    InvalidSize,
    /// The selected shell cannot run on this platform.
    UnsupportedShell,
    /// The input chunk exceeds the bounded request size.
    InputTooLarge,
    /// Clipboard text has unsafe controls or an unprotected line break.
    UnsafePaste,
    /// The worker is busy and did not accept this request.
    QueueBusy,
    /// The process or request queue is no longer running.
    Closed,
    /// Starting the PTY, shell, or a worker thread failed.
    Start(String),
}

impl fmt::Display for TerminalError {
    /// Format this error for the status line, without including terminal output.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize => f.write_str("Terminal rows or columns are out of range."),
            Self::UnsupportedShell => f.write_str("This shell is not supported on this platform."),
            Self::InputTooLarge => {
                f.write_str("This input exceeds the terminal's per-request limit.")
            }
            Self::UnsafePaste => {
                f.write_str("Paste blocked: control characters or unprotected multiline text.")
            }
            Self::QueueBusy => f.write_str("Terminal input is busy; try again."),
            Self::Closed => f.write_str("The shell has exited."),
            Self::Start(reason) => write!(f, "Could not start the terminal: {reason}"),
        }
    }
}

impl std::error::Error for TerminalError {}

/// One contiguous run of cells sharing the same visible ANSI styles.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Span {
    /// UTF-8 contents; columns without text are represented by spaces.
    pub text: String,
    /// Explicit foreground RGB; `None` means use the theme foreground.
    pub fg: Option<[u8; 3]>,
    /// Explicit background RGB; `None` means use the theme background.
    pub bg: Option<[u8; 3]>,
    /// Whether the terminal requested bold text.
    pub bold: bool,
}

/// Immutable view of the current emulator viewport and process state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    /// Visible rows as plain text, suitable for copying.
    pub lines: Vec<String>,
    /// The same visible rows as grouped ANSI styles.
    pub styled: Vec<Vec<Span>>,
    /// The zero-based cursor row and column, before any view offset.
    pub cursor: (u16, u16),
    /// Whether the cursor should be drawn in the current viewport.
    pub show_cursor: bool,
    /// Whether arrows should use application-mode escape sequences.
    pub application_cursor: bool,
    /// Whether clipboard text may use ANSI bracketed paste.
    pub bracketed_paste: bool,
    /// Whether the shell or its output reader is still active.
    pub running: bool,
    /// Native exit status, if the shell has finished and supplied a status.
    pub exit_code: Option<u32>,
    /// Total bytes consumed from the native output stream, including ANSI bytes.
    pub output_bytes: u64,
    /// Cursor-status reports successfully written back to the native PTY.
    pub cursor_replies_sent: u64,
    /// Last asynchronous PTY error, if a native I/O operation failed.
    pub error: Option<String>,
}

/// A navigation key with a mode-dependent terminal representation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Navigation {
    /// Move the cursor up.
    Up,
    /// Move the cursor down.
    Down,
    /// Move the cursor right.
    Right,
    /// Move the cursor left.
    Left,
    /// Jump to the start of the line.
    Home,
    /// Jump to the end of the line.
    End,
    /// Delete the character at the cursor.
    Delete,
    /// Send a Page Up key to the shell's foreground application.
    PageUp,
    /// Send a Page Down key to the shell's foreground application.
    PageDown,
}

impl Navigation {
    /// Encode this key as terminal input. `application_cursor` selects
    /// SS3 versus CSI for arrows, Home and End; paging and Delete are fixed.
    ///
    /// ```
    /// use flux_terminal::terminal::Navigation;
    /// assert_eq!(Navigation::Up.sequence(false), b"\x1b[A");
    /// assert_eq!(Navigation::Up.sequence(true), b"\x1bOA");
    /// ```
    pub fn sequence(self, application_cursor: bool) -> &'static [u8] {
        match (self, application_cursor) {
            (Self::Up, false) => b"\x1b[A",
            (Self::Up, true) => b"\x1bOA",
            (Self::Down, false) => b"\x1b[B",
            (Self::Down, true) => b"\x1bOB",
            (Self::Right, false) => b"\x1b[C",
            (Self::Right, true) => b"\x1bOC",
            (Self::Left, false) => b"\x1b[D",
            (Self::Left, true) => b"\x1bOD",
            (Self::Home, false) => b"\x1b[H",
            (Self::Home, true) => b"\x1bOH",
            (Self::End, false) => b"\x1b[F",
            (Self::End, true) => b"\x1bOF",
            (Self::Delete, _) => b"\x1b[3~",
            (Self::PageUp, _) => b"\x1b[5~",
            (Self::PageDown, _) => b"\x1b[6~",
        }
    }
}

/// A cursor-position reply from the parser, coalesced into a single slot.
#[derive(Default)]
struct ProtocolReplies {
    cursor: Option<(u16, u16, bool)>,
}

impl Callbacks for ProtocolReplies {
    /// Handle the standard/private cursor-status query through parsed CSI data.
    /// Responses use only bounded emulator coordinates, never raw child text.
    fn unhandled_csi(
        &mut self,
        screen: &mut Screen,
        i1: Option<u8>,
        i2: Option<u8>,
        params: &[&[u16]],
        action: char,
    ) {
        if action == 'n' && matches!(i1, None | Some(b'?')) && i2.is_none() && params == [&[6]] {
            let (row, col) = screen.cursor_position();
            let (rows, cols) = screen.size();
            self.cursor = Some((
                row.saturating_add(1).min(rows),
                col.saturating_add(1).min(cols),
                i1.is_some(),
            ));
        }
    }
}

/// Construct a `rows × cols` emulator with bounded history and CSI replies.
fn terminal_parser(rows: u16, cols: u16, history: usize) -> Parser<ProtocolReplies> {
    Parser::new_with_callbacks(rows, cols, history, ProtocolReplies::default())
}

/// The terminal emulator and native session flags, protected together.
struct State {
    parser: Parser<ProtocolReplies>,
    process_running: bool,
    reader_running: bool,
    exit_code: Option<u32>,
    output_bytes: u64,
    cursor_replies_sent: u64,
    error: Option<String>,
}

/// Shared worker state and a lightweight UI change counter.
struct Shared {
    state: Mutex<State>,
    revision: AtomicU64,
}

impl Shared {
    /// Borrow the emulator and lifecycle state; recover the last data on poisoning.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Advance the observable revision after a state mutation.
    fn modified(&self) {
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Set the latest worker failure message and notify snapshot consumers.
    fn fail(&self, error: String) {
        self.lock().error = Some(error);
        self.modified();
    }
}

/// Input commands applied in order by the PTY I/O worker.
enum Request {
    Write(Vec<u8>),
    Resize(PtySize),
    Wake,
}

/// A real shell controlled through a native PTY, with a bounded ANSI viewport.
///
/// The handle owns the session lifetime. Dropping it requests asynchronous
/// shutdown and does not wait for the shell on the calling thread.
pub struct Terminal {
    shared: Arc<Shared>,
    requests: SyncSender<Request>,
    _lifetime: Sender<()>,
}

impl Terminal {
    /// Open a native PTY with `rows × cols` cells and start the default shell.
    ///
    /// Returns a session or a typed setup error. Startup can allocate native
    /// resources and spawn a process; call it from a background task.
    ///
    /// ```no_run
    /// use flux_terminal::terminal::Terminal;
    /// let terminal = Terminal::spawn(24, 80)?;
    /// terminal.write(b"echo Flux\r")?;
    /// # Ok::<(), flux_terminal::terminal::TerminalError>(())
    /// ```
    pub fn spawn(rows: u16, cols: u16) -> Result<Self, TerminalError> {
        Self::spawn_shell(Shell::Default, rows, cols)
    }

    /// Start the selected local `shell` on a fresh `rows × cols` native PTY.
    ///
    /// Empty or oversized dimensions fail before opening any native resources.
    /// An unavailable shell, PTY or worker returns setup failure without
    /// leaving the application responsible for reaping a process.
    pub fn spawn_shell(shell: Shell, rows: u16, cols: u16) -> Result<Self, TerminalError> {
        let size = grid_size(rows, cols)?;
        let command = shell_command(shell)?;
        let pair = native_pty_system()
            .openpty(size)
            .map_err(|err| TerminalError::Start(format!("open PTY: {err}")))?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|err| TerminalError::Start(format!("open PTY reader: {err}")))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|err| TerminalError::Start(format!("open PTY writer: {err}")))?;
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|err| TerminalError::Start(format!("launch shell: {err}")))?;
        drop(pair.slave);

        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                parser: terminal_parser(rows, cols, SCROLLBACK_LINES),
                process_running: true,
                reader_running: true,
                exit_code: None,
                output_bytes: 0,
                cursor_replies_sent: 0,
                error: None,
            }),
            revision: AtomicU64::new(1),
        });
        let (lifetime, shutdown) = mpsc::channel();
        let (requests, pending) = mpsc::sync_channel(QUEUE_DEPTH);
        let guard = ChildGuard(Some(child));

        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("flux-shell-watch".into())
            .spawn(move || watch_child(guard, shutdown, &worker))
            .map_err(|err| TerminalError::Start(format!("start shell watcher: {err}")))?;

        let worker = Arc::clone(&shared);
        let reader_queue = requests.clone();
        thread::Builder::new()
            .name("flux-pty-read".into())
            .spawn(move || read_output(reader, &reader_queue, &worker))
            .map_err(|err| TerminalError::Start(format!("start PTY reader: {err}")))?;

        let worker = Arc::clone(&shared);
        thread::Builder::new()
            .name("flux-pty-control".into())
            .spawn(move || apply_requests(pair.master, writer, pending, &worker))
            .map_err(|err| TerminalError::Start(format!("start PTY control: {err}")))?;

        Ok(Self {
            shared,
            requests,
            _lifetime: lifetime,
        })
    }

    /// Queue the supplied input `bytes` without performing native I/O here.
    ///
    /// Returns success only when the bounded queue accepts the full chunk.
    /// Returns an error on oversized input, backpressure or a closed PTY.
    /// Callers supplying clipboard text should use [Self::paste] instead.
    ///
    /// ```no_run
    /// # use flux_terminal::terminal::{Terminal, TerminalError};
    /// # fn example(terminal: &Terminal) -> Result<(), TerminalError> {
    /// terminal.write(b"\x03")?; // Ctrl+C sends an interrupt byte.
    /// # Ok(()) }
    /// ```
    pub fn write(&self, bytes: &[u8]) -> Result<(), TerminalError> {
        if bytes.len() > MAX_INPUT {
            return Err(TerminalError::InputTooLarge);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        self.queue(Request::Write(bytes.to_vec()))
    }

    /// Queue `key` using the emulator's current application-cursor mode.
    /// Returns the same acceptance and error states as [Self::write].
    pub fn navigate(&self, key: Navigation) -> Result<(), TerminalError> {
        let mode = self.shared.lock().parser.screen().application_cursor();
        self.write(key.sequence(mode))
    }

    /// Queue clipboard `text` safely for the current screen mode.
    ///
    /// Rejects ESC and other control characters (apart from tab and line
    /// breaks). Line breaks are accepted only while the receiving application
    /// has enabled bracketed paste. The data and delimiters queue atomically.
    pub fn paste(&self, text: &str) -> Result<(), TerminalError> {
        let bracketed = self.shared.lock().parser.screen().bracketed_paste();
        self.write(&paste_bytes(text, bracketed)?)
    }

    /// Queue a native resize to the supplied grid `rows × cols`.
    ///
    /// Returns once accepted, not after the process handles the resize.
    /// Limits are 1–160 rows and 1–320 columns, inclusive. The emulator
    /// changes after the native resize succeeds.
    pub fn resize(&self, rows: u16, cols: u16) -> Result<(), TerminalError> {
        self.queue(Request::Resize(grid_size(rows, cols)?))
    }

    /// Read a revision that changes when output, viewport or process state changes.
    ///
    /// UIs may poll this without taking an emulator lock, and rebuild the
    /// snapshot only if it differs from the previously rendered revision.
    pub fn revision(&self) -> u64 {
        self.shared.revision.load(Ordering::Acquire)
    }

    /// Copy the visible viewport, ANSI spans, cursor and session state.
    ///
    /// The result owns its text and can outlive this handle. It does not
    /// copy the hidden scrollback, contact the child or perform disk I/O.
    pub fn snapshot(&self) -> Snapshot {
        let state = self.shared.lock();
        render_snapshot(&state)
    }

    /// Set scrollback offset to `lines` above the bottom; zero follows live output.
    ///
    /// The emulator silently clamps offsets to retained history. Use
    /// [Self::scrollback_position] to read the effective offset.
    pub fn scrollback(&self, lines: usize) {
        let mut state = self.shared.lock();
        let screen = state.parser.screen_mut();
        let before = screen.scrollback();
        screen.set_scrollback(lines);
        if screen.scrollback() != before {
            self.shared.modified();
        }
    }

    /// Return the effective number of lines above the live terminal viewport.
    pub fn scrollback_position(&self) -> usize {
        self.shared.lock().parser.screen().scrollback()
    }

    /// Enqueue a validated internal `request`; report pressure or shell exit.
    fn queue(&self, request: Request) -> Result<(), TerminalError> {
        if !self.shared.lock().process_running {
            return Err(TerminalError::Closed);
        }
        self.requests.try_send(request).map_err(|err| match err {
            TrySendError::Full(_) => TerminalError::QueueBusy,
            TrySendError::Disconnected(_) => TerminalError::Closed,
        })
    }
}

/// Restore the child to a reaped state if setup or shutdown stops its watcher.
struct ChildGuard(Option<Box<dyn Child + Send + Sync>>);

impl Drop for ChildGuard {
    /// Kill and reap a child that has not already been collected.
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

/// Validate `rows` and `cols`, returning a portable PTY grid.
fn grid_size(rows: u16, cols: u16) -> Result<PtySize, TerminalError> {
    if !(1..=MAX_ROWS).contains(&rows) || !(1..=MAX_COLS).contains(&cols) {
        return Err(TerminalError::InvalidSize);
    }
    Ok(PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    })
}

/// Convert a `shell` profile to an argument-separated local process request.
fn shell_command(shell: Shell) -> Result<CommandBuilder, TerminalError> {
    let power_shell = if cfg!(windows) {
        "powershell.exe"
    } else {
        "pwsh"
    };
    let mut command = match shell {
        Shell::Default if cfg!(windows) => CommandBuilder::new(power_shell),
        Shell::Default => CommandBuilder::new(
            std::env::var_os("SHELL")
                .filter(|path| std::path::Path::new(path).is_absolute())
                .unwrap_or_else(|| "/bin/sh".into()),
        ),
        Shell::PowerShell => CommandBuilder::new(power_shell),
        Shell::CommandPrompt if cfg!(windows) => CommandBuilder::new("cmd.exe"),
        Shell::CommandPrompt => return Err(TerminalError::UnsupportedShell),
        Shell::Bash => CommandBuilder::new("bash"),
    };
    if matches!(shell, Shell::PowerShell) || (cfg!(windows) && matches!(shell, Shell::Default)) {
        command.arg("-NoLogo");
        command.arg("-NoExit");
        command.arg("-EncodedCommand");
        command.arg(encode_powershell_command(POWERSHELL_SESSION_INIT));
    }
    if matches!(shell, Shell::CommandPrompt) {
        command.arg("/D");
    }
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    Ok(command)
}

/// Return the standard Base64 encoding of the UTF-16LE PowerShell `script`.
///
/// PowerShell's documented `-EncodedCommand` format keeps the fixed bootstrap
/// in one argument on Windows and Unix, regardless of embedded quotes/newlines.
fn encode_powershell_command(script: &str) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let utf16_le: Vec<_> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut encoded = String::with_capacity(utf16_le.len().div_ceil(3) * 4);
    for chunk in utf16_le.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or(0);
        let c = chunk.get(2).copied().unwrap_or(0);
        encoded.push(char::from(DIGITS[usize::from(a >> 2)]));
        encoded.push(char::from(DIGITS[usize::from((a & 3) << 4 | b >> 4)]));
        encoded.push(if chunk.len() > 1 {
            char::from(DIGITS[usize::from((b & 15) << 2 | c >> 6)])
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            char::from(DIGITS[usize::from(c & 63)])
        } else {
            '='
        });
    }
    encoded
}

/// Validate and encode clipboard `text` for the selected bracketed-paste mode.
fn paste_bytes(text: &str, bracketed: bool) -> Result<Vec<u8>, TerminalError> {
    if text.len() > MAX_INPUT - if bracketed { 12 } else { 0 } {
        return Err(TerminalError::InputTooLarge);
    }
    if text.chars().any(|c| {
        (c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
            || (!bracketed && matches!(c, '\r' | '\n'))
    }) {
        return Err(TerminalError::UnsafePaste);
    }
    let mut result = Vec::with_capacity(text.len() + if bracketed { 12 } else { 0 });
    if bracketed {
        result.extend_from_slice(b"\x1b[200~");
    }
    result.extend_from_slice(text.as_bytes());
    if bracketed {
        result.extend_from_slice(b"\x1b[201~");
    }
    Ok(result)
}

/// Parse bounded chunks from `reader`, notify snapshot readers through `shared`,
/// and request a writer wake through `requests` when CSI requires a reply.
fn read_output(mut reader: Box<dyn Read + Send>, requests: &SyncSender<Request>, shared: &Shared) {
    let mut bytes = [0u8; 8192];
    loop {
        match reader.read(&mut bytes) {
            Ok(0) => break,
            Ok(len) => {
                let needs_reply = {
                    let mut state = shared.lock();
                    state.output_bytes = state.output_bytes.saturating_add(len as u64);
                    state.parser.process(&bytes[..len]);
                    state.parser.callbacks().cursor.is_some()
                };
                // A full queue already wakes the worker, which always picks a
                // pending protocol reply before processing unrelated UI input.
                if needs_reply {
                    let _ = requests.try_send(Request::Wake);
                }
                shared.modified();
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => break,
            // Linux PTY masters report EOF as EIO when their slave is closed.
            #[cfg(target_os = "linux")]
            Err(err) if err.raw_os_error() == Some(5) => break,
            Err(err) => {
                shared.fail(format!("Read from PTY: {err}"));
                break;
            }
        }
    }
    shared.lock().reader_running = false;
    shared.modified();
}

/// Send queued data to `writer` and resize `master` from `pending` in order.
/// Successful resizes update the emulator associated with `shared`.
fn apply_requests(
    master: Box<dyn MasterPty + Send>,
    mut writer: Box<dyn Write + Send>,
    pending: Receiver<Request>,
    shared: &Shared,
) {
    while shared.lock().process_running {
        let request = match pending.recv_timeout(Duration::from_millis(50)) {
            Ok(request) => request,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let cursor = shared.lock().parser.callbacks_mut().cursor.take();
        if let Some((row, col, is_private)) = cursor {
            // ConPTY may block all output until an initial cursor-state reply.
            let prefix = if is_private { "?" } else { "" };
            // Write the entire escape sequence together. Using write! on the
            // pipe may split one CSI report into multiple native writes.
            let reply = format!("\x1b[{prefix}{row};{col}R");
            if let Err(err) = writer.write_all(reply.as_bytes()) {
                shared.fail(format!("Reply to PTY cursor query: {err}"));
                break;
            }
            let mut state = shared.lock();
            state.cursor_replies_sent = state.cursor_replies_sent.saturating_add(1);
            shared.modified();
        }
        match request {
            Request::Wake => {}
            Request::Write(bytes) => {
                // The native writer is unbuffered. A Windows pipe flush can
                // wait on ConPTY and prevent the protocol reply from being sent.
                if let Err(err) = writer.write_all(&bytes) {
                    if shared.lock().process_running {
                        shared.fail(format!("Write to PTY: {err}"));
                    }
                    break;
                }
            }
            Request::Resize(size) => {
                if shared.lock().parser.screen().size() == (size.rows, size.cols) {
                    continue;
                }
                // Never hold the emulator lock across native resize: ConPTY
                // may need its reader to drain output before the call returns.
                let result = master.resize(size);
                let mut state = shared.lock();
                match result {
                    Ok(()) => state.parser.screen_mut().set_size(size.rows, size.cols),
                    Err(err) => state.error = Some(format!("Resize PTY: {err}")),
                }
                shared.modified();
            }
        }
    }
}

/// Reap `child` on natural exit, or have its guard terminate and reap it
/// when `shutdown` disconnects. Report the lifecycle change to `shared`.
fn watch_child(mut child: ChildGuard, shutdown: Receiver<()>, shared: &Shared) {
    while let Some(process) = child.0.as_mut() {
        match process.try_wait() {
            Ok(Some(status)) => {
                shared.lock().exit_code = Some(status.exit_code());
                child.0 = None;
                break;
            }
            Ok(None) => {}
            Err(err) => {
                shared.fail(format!("Wait for shell: {err}"));
                break;
            }
        }
        if !matches!(
            shutdown.recv_timeout(Duration::from_millis(50)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            break;
        }
    }
    shared.lock().process_running = false;
    shared.modified();
}

/// Build a view of `state` without observing any native PTY object.
fn render_snapshot(state: &State) -> Snapshot {
    let screen = state.parser.screen();
    let (rows, cols) = screen.size();
    let mut lines = Vec::with_capacity(usize::from(rows));
    let mut styled = Vec::with_capacity(usize::from(rows));
    for row in 0..rows {
        let spans = row_spans(screen, row, cols);
        let mut line = String::new();
        for span in &spans {
            line.push_str(&span.text);
        }
        line.truncate(line.trim_end_matches(' ').len());
        lines.push(line);
        styled.push(spans);
    }
    Snapshot {
        lines,
        styled,
        cursor: screen.cursor_position(),
        show_cursor: screen.scrollback() == 0 && !screen.hide_cursor(),
        application_cursor: screen.application_cursor(),
        bracketed_paste: screen.bracketed_paste(),
        running: state.process_running || state.reader_running,
        exit_code: state.exit_code,
        output_bytes: state.output_bytes,
        cursor_replies_sent: state.cursor_replies_sent,
        error: state.error.clone(),
    }
}

/// Group the visible `row` in `screen` into style runs for `cols` columns.
fn row_spans(screen: &Screen, row: u16, cols: u16) -> Vec<Span> {
    let mut spans: Vec<Span> = Vec::new();
    for col in 0..cols {
        let Some(cell) = screen.cell(row, col) else {
            continue;
        };
        if cell.is_wide_continuation() {
            continue;
        }
        let (mut fg, mut bg) = (ansi_rgb(cell.fgcolor()), ansi_rgb(cell.bgcolor()));
        if cell.inverse() {
            // A reversed default pair needs explicit fallbacks; swapping two
            // absent values would otherwise lose the requested contrast.
            (fg, bg) = (
                Some(bg.unwrap_or([18, 23, 32])),
                Some(fg.unwrap_or([224, 231, 245])),
            );
        }
        let bold = cell.bold();
        let text = if cell.has_contents() {
            cell.contents()
        } else {
            " "
        };
        if let Some(last) = spans
            .last_mut()
            .filter(|span| (span.fg, span.bg, span.bold) == (fg, bg, bold))
        {
            last.text.push_str(text);
        } else {
            spans.push(Span {
                text: text.to_owned(),
                fg,
                bg,
                bold,
            });
        }
    }
    spans
}

/// Convert explicit ANSI `color` to RGB, or return none for theme defaults.
fn ansi_rgb(color: Color) -> Option<[u8; 3]> {
    const BASIC: [[u8; 3]; 16] = [
        [0, 0, 0],
        [205, 0, 0],
        [0, 205, 0],
        [205, 205, 0],
        [0, 0, 238],
        [205, 0, 205],
        [0, 205, 205],
        [229, 229, 229],
        [127, 127, 127],
        [255, 0, 0],
        [0, 255, 0],
        [255, 255, 0],
        [92, 92, 255],
        [255, 0, 255],
        [0, 255, 255],
        [255, 255, 255],
    ];
    const CUBE: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match color {
        Color::Default => None,
        Color::Rgb(r, g, b) => Some([r, g, b]),
        Color::Idx(index @ 0..=15) => Some(BASIC[usize::from(index)]),
        Color::Idx(index @ 16..=231) => {
            let index = usize::from(index - 16);
            Some([CUBE[index / 36], CUBE[index / 6 % 6], CUBE[index % 6]])
        }
        Color::Idx(index) => Some([8 + (index - 232) * 10; 3]),
    }
}

#[cfg(test)]
mod tests;
