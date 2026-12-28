## New in 2.1

- **Linux version.** Same search, same disk map, with the desktop's own Trash, file manager and personal folders.
- **Delete from the disk map.** `Delete` moves an item to the Recycle Bin or Trash, `Shift+Delete` deletes for good after asking. The map stays still: what you delete keeps its place with a red outline, and its name is struck through in the lists, until you press `F5`.
- Nothing is ever erased behind your back. If an item is too big for the Windows Recycle Bin, Deep Search asks first, where Windows would erase it silently.
- `date:7d`, `date:2w` and `date:1y` now work, next to the French `date:7j`.

## Install

- **Windows**: extract the `.zip` and run `deep_search.exe`. The program is not signed, so SmartScreen may ask you to confirm the first time.
- **Linux**: extract the `.tar.gz` and run `./deep_search`, or `./install.sh` to add it to your applications menu. It needs glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36).

The interface is in French; searches understand French and English. `SHA256SUMS.txt` lets you check your download.
