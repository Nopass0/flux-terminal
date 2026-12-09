use super::*;

/// Verify ANSI spans, Unicode width, a color cube and cursor mode.
#[test]
fn ansi_viewport_preserves_styled_runs_and_wide_text() {
    let mut parser = terminal_parser(4, 12, 5);
    parser.process("\x1b[1;31mred\x1b[0m\x1b[38;5;46m界\x1b[0m!\x1b[?1h".as_bytes());
    let state = State {
        parser,
        process_running: true,
        reader_running: true,
        exit_code: None,
        output_bytes: 0,
        cursor_replies_sent: 0,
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

/// Verify UTF-16LE, surrogate pairs and every Base64 padding boundary.
#[test]
fn powershell_command_encoding_matches_utf16le_vectors() {
    assert_eq!(encode_powershell_command(""), "");
    assert_eq!(encode_powershell_command("А😀"), "EAQ92ADe");
    assert_eq!(encode_powershell_command("А😀a"), "EAQ92ADeYQA=");
    assert_eq!(encode_powershell_command("А😀ab"), "EAQ92ADeYQBiAA==");
}

/// A colored Cyrillic prompt must survive byte-fragmented UTF-8 and a TUI
/// entering and leaving the alternate screen without substituting glyphs.
#[test]
fn split_cyrillic_prompt_survives_alternate_screen() {
    let mut parser = terminal_parser(5, 32, 12);
    for byte in b"\x1b[38;2;122;194;165m"
        .iter()
        .chain("Флюкс › ".as_bytes())
    {
        parser.process(std::slice::from_ref(byte));
    }
    parser.process(b"\x1b[0m");
    let mut state = State {
        parser,
        process_running: true,
        reader_running: true,
        exit_code: None,
        output_bytes: 0,
        cursor_replies_sent: 0,
        error: None,
    };
    let original = render_snapshot(&state);
    assert_eq!(original.lines[0], "Флюкс ›");
    assert_eq!(original.styled[0][0].fg, Some([122, 194, 165]));
    state.parser.process(b"\x1b[?1049h\x1b[H\x1b[?25l");
    for byte in "Таблица ┃ ✓".as_bytes() {
        state.parser.process(std::slice::from_ref(byte));
    }
    let app = render_snapshot(&state);
    assert!(state.parser.screen().alternate_screen());
    assert_eq!(app.lines[0], "Таблица ┃ ✓");
    assert!(!app.show_cursor);
    state.parser.process(b"\x1b[?1049l\x1b[?25h");
    assert!(!state.parser.screen().alternate_screen());
    assert_eq!(render_snapshot(&state), original);
}

/// DSR must parse across read boundaries and store only bounded coordinates.
#[test]
fn cursor_query_responds_only_to_real_csi_and_coalesces() {
    let mut parser = terminal_parser(5, 10, 0);
    parser.process(b"\x1b[3;7H\x1b[6");
    assert_eq!(parser.callbacks().cursor, None);
    parser.process(b"n");
    assert_eq!(parser.callbacks_mut().cursor.take(), Some((3, 7, false)));
    parser.process(b"\x1b[6;1n\x1b[5n\x1b[6 n");
    assert_eq!(parser.callbacks().cursor, None);
    parser.process(b"\x1b[1;1H\x1b[6n\x1b[5;10H\x1b[?6n");
    assert_eq!(parser.callbacks_mut().cursor.take(), Some((5, 10, true)));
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

/// Exercise the full DSR wire path: a child emits an actual CSI query and
/// reads the host's exact response from the same live PTY.
#[cfg(target_os = "linux")]
#[test]
fn linux_pty_returns_real_cursor_position_to_child() {
    let terminal = Terminal::spawn(10, 88).unwrap();
    terminal
        .write(
            concat!(
                "stty -icanon -echo; ",
                "printf '\\033[2J\\033[1;1H\\033[6n'; ",
                "reply=$(timeout --foreground 2 dd bs=1 count=6 2>/dev/null); stty sane; ",
                "if test \"$reply\" = \"$(printf '\\033[1;1R')\"; ",
                "then printf '\\nFLUX-DSR-%s\\n' OK; ",
                "else printf '\\nFLUX-DSR-%s\\n' INVALID; fi\r"
            )
            .as_bytes(),
        )
        .unwrap();
    let seen = wait_for(&terminal, |view| {
        view.lines
            .iter()
            .any(|line| line.trim() == "FLUX-DSR-OK" || line.trim() == "FLUX-DSR-INVALID")
    });
    assert!(
        seen.lines.iter().any(|line| line.trim() == "FLUX-DSR-OK"),
        "{:?}",
        seen.lines
    );
    terminal.write(b"exit\r").unwrap();
    assert_eq!(wait_for(&terminal, |view| !view.running).exit_code, Some(0));
}

/// Verify an actual Windows ConPTY can stream a distinct command response
/// and close after its native shell exits.
#[cfg(windows)]
#[test]
fn windows_conpty_roundtrip_and_exit() {
    let terminal = Terminal::spawn_shell(Shell::CommandPrompt, 16, 90).unwrap();
    wait_for(&terminal, |view| {
        view.lines.iter().any(|line| line.trim_end().ends_with('>'))
    });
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

/// Verify the real Windows PowerShell session: UTF-8 code pages, a colored
/// prompt, PSReadLine bindings, completion and arrow-driven history.
#[cfg(windows)]
#[test]
fn windows_powershell_utf8_theme_completion_and_history() {
    let terminal = Terminal::spawn_shell(Shell::PowerShell, 30, 110).unwrap();
    wait_for(&terminal, |view| {
        view.lines.iter().any(|line| line.trim_end().ends_with('>'))
    });
    // Restrict the test's history changes to the child after this setup.
    terminal.write(concat!(
        "Set-PSReadLineOption -HistorySaveStyle SaveNothing; ",
        "function global:prompt { Write-Host 'FLUX-PS>' -ForegroundColor Green -NoNewline; ' ' }; ",
        "function global:FluxProbeCompletion { [Console]::WriteLine('FLUX-'+'COMPLETED') }; ",
        "$global:FluxProbeHistory=0; ",
        "[Console]::WriteLine(('{0}:{1}:{2}' -f [Console]::InputEncoding.CodePage,",
        "[Console]::OutputEncoding.CodePage,$OutputEncoding.CodePage)); ",
        "$keys=Get-PSReadLineKeyHandler -Bound; ",
        "foreach ($name in @('Tab','UpArrow','DownArrow')) { ",
        "[Console]::WriteLine((($keys|Where-Object Key -eq $name).Function)) }\r"
    ).as_bytes()).unwrap();
    let setup = wait_for(&terminal, |view| {
        has_line(view, "65001:65001:65001")
            && has_line(view, "MenuComplete")
            && has_line(view, "PreviousHistory")
            && has_line(view, "NextHistory")
            && view.styled.iter().flatten().any(|span| {
                span.text.contains("FLUX-PS>")
                    && span.fg.is_some_and(|[r, g, b]| {
                        g > r.saturating_add(32) && g > b.saturating_add(32)
                    })
            })
    });
    assert!(setup.running);

    terminal
        .write("[Console]::WriteLine(('Флюкс-'+'Привет'))\r".as_bytes())
        .unwrap();
    wait_for(&terminal, |view| has_line(view, "Флюкс-Привет"));

    terminal.write(b"FluxProbeCompleti\t\r").unwrap();
    wait_for(&terminal, |view| has_line(view, "FLUX-COMPLETED"));

    terminal.write(b"$global:FluxProbeHistory++; [Console]::WriteLine(('FLUX-'+'HIST-')+$global:FluxProbeHistory)\r").unwrap();
    wait_for(&terminal, |view| has_line(view, "FLUX-HIST-1"));
    terminal.navigate(Navigation::Up).unwrap();
    terminal.write(b"\r").unwrap();
    wait_for(&terminal, |view| has_line(view, "FLUX-HIST-2"));
    terminal.navigate(Navigation::Up).unwrap();
    terminal.navigate(Navigation::Down).unwrap();
    terminal
        .write(b"\r[Console]::WriteLine('FLUX-'+'HISTORY-END')\r")
        .unwrap();
    let history = wait_for(&terminal, |view| has_line(view, "FLUX-HISTORY-END"));
    assert!(!has_line(&history, "FLUX-HIST-3"));
    terminal.write(b"exit\r").unwrap();
    wait_for(&terminal, |view| !view.running);
}

/// Check a complete rendered output line, not a fragment of echoed input.
#[cfg(windows)]
fn has_line(view: &Snapshot, expected: &str) -> bool {
    view.lines.iter().any(|line| line.trim() == expected)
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
            "last screen: {:?}; running={}, bytes={}, exit={:?}, error={:?}",
            view.lines,
            view.running,
            view.output_bytes,
            view.exit_code,
            view.error
        );
        thread::sleep(Duration::from_millis(20));
    }
}
