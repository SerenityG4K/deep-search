# Deep Search

[Français](README.fr.md)

Find any file on your disks by typing what you remember of it, even roughly, then see what is filling them up. One portable program for Windows and Linux: no installation, no administrator rights, and nothing leaves your computer.

![The disk map: every file is a rectangle sized by the space it takes and colored by extension](docs/images/map.png)

The interface is in English and French. It follows the language of your system, and you can change it in the settings. Searches understand both languages at once, whichever you choose.

## Get started

1. Download the [latest release](https://github.com/SerenityG4K/deep-search/releases/latest) for your system and extract it.
2. Run `deep_search.exe` on Windows, or `./deep_search` on Linux.

The first index is built in the background and results appear as it grows. Later starts are immediate, because the index is saved and brought up to date. Only internal disks are indexed by default. Turn on network and cloud drives, such as Google Drive, from the bottom of the window.

On Linux, `./install.sh` adds Deep Search to your applications menu, for your user only.

**Windows may warn you** the first time: the program is not signed, so SmartScreen does not know it. Check your download against `SHA256SUMS.txt` if in doubt, or [build it yourself](#build-from-source).

## Search

| You type | You get |
| --- | --- |
| `invoice acme 2024` | those words in any order, in the name or the path |
| `reprot`, `fotos` | typos fixed, and words that sound alike |
| `gs` | initials: `gui_search.py` |
| `invoice` | synonyms in both languages: `facture` |
| `pdf last week` | the type and the period, real PDFs first |
| `photos from 2023 over 5 mb` | type, year and size |
| `most recent videos`, `big files` | an order, or a rough size |
| `report in documents` | a personal folder, even if you moved it |

Labels under the search box show what was understood. Click one to undo it.

![Searching for a misspelled word: the correction is offered and the results still come](docs/images/search.png)

### Exact syntax

| Syntax | Effect |
| --- | --- |
| `"annual report"` | exact phrase, taken literally |
| `report -draft` | leave a word out |
| `invoice\|quote` | either one |
| `rep*2024.pdf` | wildcards `*` and `?` |
| `re:^img_\d+` | regular expression |
| `ext:pdf,docx` or `.pdf` | extensions |
| `type:image` | image, video, audio, document, archive, code, folder |
| `size:>1gb`, `size:1mb..5mb` | size |
| `date:yesterday`, `date:2024-03`, `date:7d` | last modified |
| `in:projects`, `D:`, `/home/me` | folder or drive |
| `content:"some words"` | inside the text of files |
| `sort:size` | sort by date, size, name or relevance |

The **Inside files** button looks for your words inside files: text, code, Word, Excel, PowerPoint, OpenDocument, EPUB and PDF. The **Exact** button takes each word literally, with no synonyms or corrections.

## See what fills your disks

Press `Ctrl+D` to draw a map of everything indexed. The bigger a rectangle, the more room the file takes. Its color is that of its extension, and stays the same in every folder. Double-click a folder to go in, press `Backspace` to go back up.

Next to the map, three lists show the contents of the folder (**Contents**), the **Largest files** below it, and the weight of each extension (**Extensions**). The bar at the top shares out the space between extensions: click one to make it stand out on the map.

Sizes are the **space really used on disk**. Compressed and sparse files count for what they take, files that only exist online count for nothing, and a file with several names counts once.

### Free up space

Press `Delete` to move the selected item to the Recycle Bin (the Trash on Linux). The map does not move. What you delete stays there with a red outline, and its name is struck through in red in the lists. Press `F5` when you want everything recalculated.

![Deleted files keep their place on the map with a red outline, and their names are struck through in the list](docs/images/delete.png)

- A single file goes at once, since you can get it back. Folders and online-only files ask first, and tell you what they contain.
- `Shift+Delete` deletes for good, always after asking.
- If the bin cannot keep an item, for example because it is too big, nothing is deleted until you agree. Left to itself, Windows would erase it without a word.
- Folders that the system or your session needs are refused.
- The space is only freed once you empty the bin.

## Shortcuts

| Key | Action |
| --- | --- |
| `↑` `↓` `Page Up` `Page Down` | move through the results |
| `Enter` | open |
| `Ctrl+Enter` | show in its folder |
| `Ctrl+C` | copy the path, or the selected text |
| `Ctrl+L` | back to the search box |
| `Ctrl+P` | show or hide the details pane |
| `Ctrl+Shift+F` | search inside files |
| `Ctrl+E` | export the results as CSV or TXT |
| `Ctrl+D` | see what fills your disks |
| `F5` | on the map: recalculate |
| `Delete`, `Shift+Delete` | on the map: move to the bin, delete for good |
| `Ctrl` `+`, `Ctrl` `-` | larger or smaller interface |
| `F1` | full help |
| `Esc` | clear the search, stop reading |

## Command line

`dsq` gives the same results in a terminal and shares the application's index. It speaks the language chosen in the application.

```bash
dsq "invoice 2024" --limit 5
```

```bash
dsq --content "some words"
```

```bash
dsq --space /home --limit 20
```

## Speed

Measured on Windows with 4 million entries, a 16-core processor and two NVMe SSDs. Linux has not been measured yet.

| Operation | Time |
| --- | --- |
| Window opens | 0.3 to 0.6 s |
| Saved index loaded and brought up to date | about 0.3 s |
| Search by name or filter | 3 to 45 ms |
| Search with typo correction | 15 to 30 ms |
| Disk map opens | about 0.15 s |
| First index, in the background | 15 to 80 s |

An index of 4 million entries uses about 550 MB of memory.

## Privacy and safety

- **Everything stays local.** No connection, no account, no AI model: results come from rules and a dictionary built into the program.
- **Your files are yours.** The program changes no file, and deletes only what you ask it to delete on the map. Otherwise it writes its index, settings and log to `%LOCALAPPDATA%\DeepSearch` on Windows or `~/.local/share/deep-search` on Linux, plus the exports you request.
- **The index holds names, not contents.** You can erase it, and your history, from the settings.
- **Online files are never downloaded.** Files that only exist in the cloud are neither previewed nor read.
- **Risky files ask first.** Programs, scripts and macros need a confirmation, and names with invisible characters that disguise an extension are flagged.
- **Hostile files are contained.** PDFs are read in a separate process with limited memory and time, and every reader has size limits.

## Known limits

- Dates written with slashes are read day first, as in `15/03/2024`. `2024-03-15` and `march 15 2024` always work.
- Searching inside files reads them on the spot: there is no text index. On a whole disk it takes a while, but results arrive as they are found.
- Scanned PDFs have no text to read, and the old `.doc`, `.xls` and `.ppt` formats are not supported.
- **On Windows**, changes made while the program was closed come from the NTFS journal. On other formats, such as exFAT, the disk is read again in the background.
- **On Linux**, changes are followed live in your own folders, not in system ones. The whole index is refreshed in the background at each start. "Open with" is not available.
- The Linux version passes the automated tests, but has not had much everyday use yet. [Reports are welcome](https://github.com/SerenityG4K/deep-search/issues).

## Build from source

You need Rust 1.95 or later, with the Visual Studio Build Tools on Windows or `gcc` on Linux.

```bash
cargo build --release
```

The programs land in `target/release/`. To run the tests:

```bash
cargo test
```

The interface tests draw the real application off screen, so they need a Vulkan or DirectX driver. On a Linux machine without one, install `mesa-vulkan-drivers`. They also check that every script has a font, which takes the Noto fonts.

| Path | Role |
| --- | --- |
| `src/engine/` | index and search, independent of the interface |
| `src/ui/` | interface, built with [egui](https://github.com/emilk/egui) |
| `src/platform/` | everything specific to Windows or Linux, and the only `unsafe` code |
| `tests/ui.rs` | real sessions in the application, driven by keyboard and mouse |
| `examples/verify_index.rs` | compares the index with what is really on the disks |

Code comments are in French. [AGENTS.md](AGENTS.md) describes the design rules in English. Set `DEEPSEARCH_DATA_DIR` to keep test data, or a portable copy, away from your real index.

## License

[MIT](LICENSE). The Atkinson Hyperlegible font is under the OFL and the Phosphor icons under the MIT license: see `assets/fonts/`.
