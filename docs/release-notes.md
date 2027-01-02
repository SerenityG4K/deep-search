## Fixed in 2.2.1

- `dsq` answers at once in folders whose names contain no usable words, such as temporary and system folders (`/usr`). It could wait two minutes before answering.

## New in 2.2

- **The interface speaks English.** It follows the language of your system, English or French, and you can change it in the settings without restarting. The `dsq` command follows the same choice.
- **More plain English in searches**: `most recent videos`, `in march`, `last monday`, `march 15 2024`, `bigger than 1 gb`, `smaller than 10 mb`.
- **CSV exports open in columns** in Excel outside French-speaking countries too: they use the separator set in Windows.

## Install

- **Windows**: extract the `.zip` and run `deep_search.exe`. The program is not signed, so SmartScreen may ask you to confirm the first time.
- **Linux**: extract the `.tar.gz` and run `./deep_search`, or `./install.sh` to add it to your applications menu. It needs glibc 2.35 or later (Ubuntu 22.04, Debian 12, Fedora 36).

`SHA256SUMS.txt` lets you check your download.
