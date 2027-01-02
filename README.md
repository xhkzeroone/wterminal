# WTerminal

Windows 11 style terminal for Linux (KDE Plasma first), built on
[`w11ui`](https://github.com/xhkzeroone/w11ui) + egui, with
[`alacritty_terminal`](https://crates.io/crates/alacritty_terminal) for the terminal emulation.

![Split panes: vim, bash and fish](docs/screenshots/main.png)

| Profile menu | Settings |
| --- | --- |
| ![Profile menu](docs/screenshots/menu.png) | ![Settings](docs/screenshots/settings.png) |

```sh
git clone --recursive https://github.com/xhkzeroone/wterminal.git   # w11ui is a submodule
cd wterminal
cargo run --release              # start with the default profile
./install.sh                     # install for this user (~/.local/bin, menu entry, icon)
```

In an existing clone, `git submodule update --init` fetches `w11ui/`.

Command line: `wterminal [--new-window] [--profile NAME] [--working-directory DIR] [-e COMMAND [ARGS…]]`.
Without `--working-directory` it opens in the directory it was started from. When a WTerminal
window is open, the new tab opens in the window used last (Meta+T, Dolphin's *Open Terminal*
too), and that window is brought to the front; when it cannot be (on Wayland, started without an
activation token, e.g. from a terminal), a new window opens instead; `--new-window` (or *New window* in the menu) opens a window of its own.

`install.sh` gives it the global shortcut Meta+T (KWin's *Edit Tiles* uses Meta+T too: change
one of them in System Settings › Keyboard › Shortcuts). To make it the terminal KDE opens
(Dolphin's *Open Terminal*, F4, "run in terminal"):

```sh
kwriteconfig6 --file kdeglobals --group General --key TerminalApplication wterminal
kwriteconfig6 --file kdeglobals --group General --key TerminalService wterminal.desktop
```

## Features
- Tabs in a self-drawn title bar, window buttons as KDE's decoration has them. Drag a tab out of
  the strip to open it in a new window, or onto another WTerminal window to move it there: the
  shells keep running (the PTY is handed over to the other process, with its screen, history and
  modes).
- Real shells on a PTY: 256 colors and true color, bold / italic / underline styles (also
  curly, double, colored), strikeout, alternate screen (vim, htop, less), scrollback with a
  thin scrollbar, bracketed paste, mouse reporting for TUI programs (SGR, UTF-8, X10), focus
  reporting, OSC 8 hyperlinks, OSC 52 copy, synchronized updates.
- **+ ▾**: the arrow opens the profile menu: every shell of `/etc/shells` (one per program),
  the login shell `$SHELL` first and default. Settings and About open in real windows.
- Split panes, resized by dragging the divider or with Alt+Shift+arrows.
- Select with the mouse (double click: word, triple click: line, Alt: block, Shift: extend),
  right-click menu, Ctrl+Click opens links (OSC 8 or URLs in the text).
- Find (Ctrl+Shift+F) with match case, all matches highlighted.
- System monospace font (Nerd Font symbols and emoji as fallbacks), dark background like
  Windows Terminal, KDE accent color, light scheme when the system is light (or chosen in
  Settings).
- Input methods (fcitx5, ibus) through text-input-v3, preedit drawn at the cursor.
- Plasma Global Menu (File, Edit, View, Help) when the Global Menu applet or the decoration
  button is used.
- English and Vietnamese.
- Closing a tab, pane or window while a program runs in it asks first, naming every program
  by its command line (`git push origin main`, `htop`) and saying that closing ends them (with
  "Don't ask me again"; Enter does not close it); otherwise it closes at once, and so does a
  window with nothing running while another one has. A shell that exits with an error code keeps its pane
  open until Enter.

## Shortcuts
| Keys | |
|---|---|
| Ctrl+Shift+T | New tab (default profile) |
| Ctrl+Shift+1…9 | New tab with profile 1…9 |
| Ctrl+Shift+N | New window |
| Ctrl+Shift+D | Duplicate tab |
| Ctrl+Shift+W | Close pane (the tab with its last pane) |
| Ctrl+Tab / Ctrl+Shift+Tab | Next / previous tab |
| Ctrl+Alt+1…9 | Go to tab 1…8, 9 = last |
| Alt+Shift+Plus / Alt+Shift+Minus | Split pane right / down |
| Alt+Shift+D | Split pane (along the longer side) |
| Alt+arrows / Alt+Shift+arrows | Move to / resize pane |
| Ctrl+Shift+C / Ctrl+Shift+V | Copy / paste (also Ctrl+Insert / Shift+Insert) |
| Ctrl+C | Copy when text is selected, otherwise ^C |
| Ctrl+Shift+A | Select all |
| Ctrl+Shift+F | Find |
| Ctrl+= / Ctrl+- / Ctrl+0 | Text size bigger / smaller / reset (also Ctrl+wheel) |
| Shift+PageUp / Shift+PageDown | Scroll a page |
| Ctrl+Shift+Up / Down / Home / End | Scroll a line / to the top / to the bottom |
| Ctrl+Shift+Space | Profile menu |
| Ctrl+, | Settings |
| F11 | Full screen |

Settings are kept in `~/.config/wterminal/settings.json` and shared by all windows.

## License
Copyright (C) 2026 hong.kim

This program is free software: you can redistribute it and/or modify it under the terms of the
GNU General Public License as published by the Free Software Foundation, either version 3 of the
License, or (at your option) any later version. See [LICENSE](LICENSE).
