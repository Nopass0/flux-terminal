# Flux's Windows ConPTY patch

This is the complete source, examples and MIT license of
[portable-pty 0.9.0](https://crates.io/crates/portable-pty/0.9.0),
as published to crates.io. The original archive SHA-256 is
`b4a596a2b3d2752d94f51fac2d4a96737b8705dddd311a32b9af47211f08671e`.
The registry's extraction marker `.cargo-ok` is not part of the archive.

The only upstream code change is in `src/win/psuedocon.rs`. Flux creates
new independent terminal views, so it passes zero creation flags to
`CreatePseudoConsole` instead of inheriting a cursor or requesting
upstream-specific input and resize modes. Without that change, on the
native Windows CI runner both Cmd and PowerShell stalled at four output
bytes before the prompt. The hang persisted with a host cursor reply.
[Microsoft documents the startup round-trip for cursor inheritance](https://learn.microsoft.com/en-us/windows/console/createpseudoconsole);
the [upstream issue has a standalone reproduction](https://github.com/wezterm/wezterm/issues/6783).

Unix behavior, process creation, executable selection, I/O pipes, and
subsequent resize calls are unmodified. Flux's general terminal still
answers legitimate cursor-position queries (for example, from a TUI).
Keep the native Windows Cmd and PowerShell round-trip tests; remove this
patch when an upstream release lets callers choose standard ConPTY flags.
