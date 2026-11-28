# Key Bindings

Keyboard shortcuts and keybind configuration.

## Overview

All actions in runa are configurable via the `[keys]` section. Values can be a list of shortcuts or a single string.

## Modifier Syntax

For keys involving Ctrl, Alt/Meta or Shift, use the following syntax:

| Modifier | Bracketed              | Standard                | Result    |
|----------|------------------------|-------------------------|-----------|
| Control  | `<c-key>`              | `ctrl+key`              | Ctrl+Key  |
| Alt/Meta | `<a-key>` or `<m-key>` | `alt+key` or `meta+key` | Alt+Key   |
| Shift    | `<s-key>`              | `shift+key`             | Shift+Key |

## Key Names

| Key        | Names                           |
|------------|---------------------------------|
| Arrows     | `up`, `down`, `left`, `right`   |
| Enter      | `enter`                         |
| Escape     | `esc`                           |
| Backspace  | `backspace`, `back`             |
| Tab        | `tab`                           |
| Space      | `space`, `spc`, `" "`           |
| Page Up    | `pgup`, `pageup`, `page_up`     |
| Page Down  | `pgdn`, `pagedown`, `page_down` |
| Home / End | `home`, `end`                   |
| F-keys     | `f1` to `f12`                   |

Names are case-insensitive and also work with modifiers, e.g. `<c-pgup>`. Any other single character binds that character, e.g. `"g"` or `"?"`.

## File Operations

| Option              | Default                 | Action                                                 |
|---------------------|-------------------------|--------------------------------------------------------|
| `open_file`         | `["enter"]`             | Open the selected file or enter directory              |
| `delete`            | `["d"]`                 | Delete file (controlled by `[general] move_to_trash`)  |
| `alternate_delete`  | `["<m-d>"]`             | Alternate between moving to trash and permanent delete |
| `copy`              | `["y"]`                 | Copy file to clipboard                                 |
| `paste`             | `["p"]`                 | Paste file from clipboard                              |
| `rename`            | `["r"]`                 | Rename file                                            |
| `create`            | `["n"]`                 | Create new file                                        |
| `create_directory`  | `["N"]`                 | Create new directory                                   |
| `move_file`         | `["m"]`                 | Move file                                              |

## Navigation

| Option              | Default                 | Action                 |
|---------------------|-------------------------|------------------------|
| `go_up`             | `["k", "up"]`           | Move selection up      |
| `go_down`           | `["j", "down"]`         | Move selection down    |
| `go_parent`         | `["h", "left", "back"]` | Go to parent directory |
| `go_into_dir`       | `["l", "right"]`        | Enter directory        |
| `go_to_bottom`      | `["G"]`                 | Jump to last entry     |

## Go-To Actions (Prefix-based)

Triggered by pressing `prefix_go_to`, then the target key. Example: press `g` then `p` for `go_to_path`.

| Option              | Default                 | Action                                                          |
|---------------------|-------------------------|-----------------------------------------------------------------|
| `prefix_go_to`      | `["g"]`                 | Prefix key for go-to actions                                    |
| `go_to_top`         | `["g"]`                 | Jump to first entry                                             |
| `go_to_home`        | `["h"]`                 | Go to home directory                                            |
| `go_to_path`        | `["p"]`                 | Go to specific path (opens input dialog)                        |
| `go_to_trash`       | `["t"]`                 | Open the virtual Trash view (`trash:/`, Linux and Windows only) |

## View and Display

| Option              | Default                 | Action                                |
|---------------------|-------------------------|---------------------------------------|
| `filter`            | `["f"]`                 | Filter entries by pattern             |
| `find`              | `["s"]`                 | Search/find files (requires `fd`)     |
| `show_info`         | `["i"]`                 | Show detailed file information widget |

## Selection and Markers

| Option              | Default                 | Action                                        |
|---------------------|-------------------------|-----------------------------------------------|
| `toggle_marker`     | `["<space>"]`           | Toggle marker on current entry (multi-select) |
| `select_all`        | `["<c-a>"]`             | Select all entries in current directory       |
| `clear_markers`     | `["<c-c>"]`             | Clear all markers                             |

## Filtering and Cleanup

| Option              | Default                 | Action                                 |
|---------------------|-------------------------|----------------------------------------|
| `clear_filter`      | `["<c-f>"]`             | Clear active filter                    |
| `clear_clipboard`   | `["<f2>"]`              | Clear clipboard                        |
| `clear_all`         | `["<c-l>"]`             | Clear all (filter, clipboard, markers) |

## Sorting (Prefix-based)

Triggered by pressing `sort`, then the sort key. Example: press `o` then `e` for `sort_by_extension`.

| Option              | Default                 | Action                        |
|---------------------|-------------------------|-------------------------------|
| `sort`              | `["o"]`                 | Prefix key to trigger sorting |
| `sort_by_name`      | `["n"]`                 | Sort by filename              |
| `sort_by_natural`   | `["N"]`                 | Sort by natural order         |
| `sort_by_extension` | `["e"]`                 | Sort by file extension        |
| `sort_by_size`      | `["s"]`                 | Sort by file size             |
| `sort_by_modified`  | `["m"]`                 | Sort by modified date         |
| `sort_by_created`   | `["c"]`                 | Sort by created date          |
| `sort_by_accessed`  | `["a"]`                 | Sort by accessed date         |

## Tab Management

| Option              | Default                 | Action                 |
|---------------------|-------------------------|------------------------|
| `tab_new`           | `["<c-t>"]`             | Create new tab         |
| `tab_close`         | `["<c-w>"]`             | Close current tab      |
| `tab_next`          | `["<c-n>"]`             | Switch to next tab     |
| `tab_prev`          | `["<c-p>"]`             | Switch to previous tab |

Pressing `1` to `9` switches directly to a tab by its index.

## Widget Interaction

| Option              | Default                 | Action                                                              |
|---------------------|-------------------------|---------------------------------------------------------------------|
| `scroll_up`         | `["pgup"]`              | Scroll up in the preview pane (files and directories) and widgets   |
| `scroll_down`       | `["pgdn"]`              | Scroll down in the preview pane (files and directories) and widgets |

## General

| Option              | Default                 | Action                      |
|---------------------|-------------------------|-----------------------------|
| `quit`              | `["q", "esc"]`          | Quit runa                   |
| `reload`            | `["<c-r>"]`             | Reload the UI               |
| `keybind_help`      | `["?"]`                 | Show keybinding help dialog |

## View-Specific Keys

### Trash View (`trash:/`)

Supported on Linux and Windows. On macOS, opening the Trash view shows an unsupported notice.

| Key                                           | Action                                                          |
|-----------------------------------------------|-----------------------------------------------------------------|
| `r`                                           | Restore selected or marked items to their original location     |
| `d` / `<m-d>` (`delete` / `alternate_delete`) | Permanently delete selected or marked items (with confirmation) |
| `E`                                           | Empty trash (with confirmation)                                 |
| `h` / `Left` (`go_parent`)                    | Return to the previous directory (only when opened via `g t`)   |

Dedicated Trash tabs opened via `rn trash` or `[general.startup] tabs` stay fixed to Trash, so `go_parent`, `g h`, and `g p` do nothing there. When Trash is opened from a normal tab via `g t`, `go_parent`, `g h`, and `g p` all exit Trash.

Standard navigation (`go_up`, `go_down`, `g g`, `go_to_bottom`), markers (`toggle_marker`, `select_all`, `clear_markers`, `clear_all`), tabs, `reload`, and `keybind_help` (with `scroll_up` / `scroll_down`) also work in the Trash view.

### Command Output Overlay

When a command runs with `output = "overlay"`:

| Key                         | Action                                             |
|-----------------------------|----------------------------------------------------|
| `j` / `k`, `Down` / `Up`    | Scroll down / up                                   |
| `PgDn` / `PgUp`             | Scroll down / up 10 lines                          |
| `h` / `l`, `Left` / `Right` | Pan left / right                                   |
| `0`                         | Reset horizontal scroll                            |
| `g` / `Home`                | Jump to top                                        |
| `G` / `End`                 | Jump to bottom                                     |
| `q` / `Esc`                 | Close overlay (stops the command if still running) |

## Configuration Notes

- Multiple keybinds per action are supported.
- You can use `" "` for the space key.
- A single string works instead of an array:
  ```toml
  sort = "o"
  find = "s"
  ```
- Omit any binding to fall back to its default.
- `go_to_*` actions are triggered by pressing `prefix_go_to` (`g`), then the target key.
- `sort_by_*` actions are triggered by pressing `sort` (`o`), then the sort key.
