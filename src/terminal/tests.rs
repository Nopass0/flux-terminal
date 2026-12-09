use super::*;

/// Verify ANSI spans, Unicode width, a color cube and cursor mode.
#[test]
fn ansi_viewport_preserves_styled_runs_and_wide_text() {
    let mut parser = Parser::new(4, 12, 5);
    parser.process("\x1b[1;31mred\x1b[0m\x1b[38;5;46m界\x1b[0m!\x1b[?1h".as_bytes());
    let state = State {
        parser,
        process_running: true,
        reader_running: true,
        error: None,
    };
    let view = render_snapshot(&state);
    assert_eq!(view.lines[0], "red界!");
    assert_eq!(
        view.styled[0][0],
        Span {
            text: "red".into(),
            fg: Some([205, 0, 0]),
            bg: None,
            bold: true
        }
    );
    assert_eq!(view.styled[0][1].text, "界");
    assert_eq!(view.styled[0][1].fg, Some([0, 255, 0]));
    assert_eq!(view.cursor, (0, 6));
    assert!(view.application_cursor);
    assert!(view.show_cursor);
}

/// Test rejected sizes and paste controls before native I/O.
#[test]
fn validates_grid_and_clipboard_boundaries() {
    assert_eq!(grid_size(0, 80).unwrap_err(), TerminalError::InvalidSize);
    assert_eq!(
        grid_size(24, MAX_COLS + 1).unwrap_err(),
        TerminalError::InvalidSize
    );
    assert_eq!(paste_bytes("x\ny", false), Err(TerminalError::UnsafePaste));
    assert_eq!(
        paste_bytes("\x1b[201~exit\n", true),
        Err(TerminalError::UnsafePaste)
    );
    assert_eq!(
        paste_bytes("ok\nnext", true).unwrap(),
        b"\x1b[200~ok\nnext\x1b[201~"
    );
    assert_eq!(
        paste_bytes(&"x".repeat(MAX_INPUT - 11), true),
        Err(TerminalError::InputTooLarge)
    );
}

/// Run an actual shell, confirm resize in that shell, and observe clean exit.
#[cfg(unix)]
#[test]
fn native_pty_keeps_session_and_applies_resize() {
    let terminal = Terminal::spawn(12, 80).unwrap();
    let original = terminal.revision();
    terminal.write(b"printf '\\nFLUX-%s\\n' PTY\r").unwrap();
    assert!(wait_for(&terminal, |view| view.lines.iter().any(|l| l == "FLUX-PTY")).running);
    assert_ne!(terminal.revision(), original);
    terminal.resize(13, 74).unwrap();
    terminal.write(b"stty size\r").unwrap();
    let resized = wait_for(&terminal, |view| {
        view.lines.iter().any(|l| l.trim() == "13 74")
    });
    assert_eq!(resized.lines.len(), 13);
    terminal.write(b"exit\r").unwrap();
    let done = wait_for(&terminal, |view| !view.running);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert_eq!(terminal.write(b"x"), Err(TerminalError::Closed));
}

/// Verify an actual Windows ConPTY can stream a distinct command response
/// and close after its native shell exits.
#[cfg(windows)]
#[test]
fn windows_conpty_roundtrip_and_exit() {
    let terminal = Terminal::spawn_shell(Shell::CommandPrompt, 16, 90).unwrap();
    terminal.write(b"echo FLUX-REAL-CONPTY\r").unwrap();
    let view = wait_for(&terminal, |view| {
        view.lines
            .iter()
            .any(|line| line.trim() == "FLUX-REAL-CONPTY")
    });
    assert!(view.running);
    terminal.write(b"exit\r").unwrap();
    let done = wait_for(&terminal, |view| !view.running);
    assert!(done.error.is_none(), "{:?}", done.error);
    assert_eq!(terminal.write(b"x"), Err(TerminalError::Closed));
}

/// Poll `terminal` until `expected` matches; fail with the final visible screen.
#[cfg(any(unix, windows))]
fn wait_for(terminal: &Terminal, expected: impl Fn(&Snapshot) -> bool) -> Snapshot {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        let view = terminal.snapshot();
        if expected(&view) {
            return view;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "last screen: {:?}",
            view.lines
        );
        thread::sleep(Duration::from_millis(20));
    }
}
