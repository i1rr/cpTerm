```
 ██████╗ ██████╗ ████████╗
██╔════╝ ██╔══██╗╚══██╔══╝
██║      ██████╔╝   ██║
██║      ██╔═══╝    ██║
╚██████╗ ██║        ██║
 ╚═════╝ ╚═╝        ╚═╝
```

Dual-pane TUI file explorer in the style of Total Commander, written in Rust.
Single native binary. Some features use system tools.

![cpt screenshot](assets/screenshot.png)

## Features

- Dual-pane navigation, arrow keys only
- Copy / move / rename / delete with conflict resolution
- Status-bar item counts for local copy, move and delete operations; F5 also shows the current filename and bytes copied for local files of 1 MiB or larger
- Multi-select (Space, Ctrl+A) with size totals
- Quick filter (Ctrl+F) on the active pane
- Bookmarks panel (Ctrl+B), persisted to disk
- Drives / mounts panel (Alt+F1, Alt+F2, Ctrl+\\) for Windows drive letters and Unix mount points
- 256-color theme editor (Ctrl+T) with live preview
- Embedded text editor (Enter on a file): undo/redo, search, copy/paste
- Archive extraction: `.zip`, `.tar.*`, `.7z`, `.rar`, `.gz`, `.bz2`, `.xz`
- SSH/SFTP remote browsing (`ssh user@host`)
- Async task runner with live output window
- Session restore on launch

## Download and run

Download a ready-to-run binary from the [latest stable release](https://github.com/i1rr/cpTerm/releases/latest).
No Rust installation is needed. Extract the archive and run `cpt` in a 256-color terminal.

| Platform | Download |
|----------|----------|
| Windows x64 | [ZIP](https://github.com/i1rr/cpTerm/releases/latest/download/cpt-windows-x86_64.zip) |
| Linux x64 (glibc 2.35+, including Ubuntu 22.04+) | [tar.gz](https://github.com/i1rr/cpTerm/releases/latest/download/cpt-linux-x86_64.tar.gz) |
| macOS 13+ (Apple silicon) | [tar.gz](https://github.com/i1rr/cpTerm/releases/latest/download/cpt-macos-aarch64.tar.gz) |
| macOS 13+ (Intel) | [tar.gz](https://github.com/i1rr/cpTerm/releases/latest/download/cpt-macos-x86_64.tar.gz) |

On Windows, open PowerShell in the extracted folder and run `.\cpt.exe`.
The Windows download includes the C runtime; no Visual C++ runtime installation is needed.
On Linux and macOS, run `./cpt` from the extracted folder. Move the executable
to a directory on your `PATH` to use `cpt` from anywhere.

Each release includes `SHA256SUMS`; archives include `BUILD.json` with the
version, source commit and target. Verify an archive with
`sha256sum -c SHA256SUMS --ignore-missing` on Linux, `shasum -a 256 <archive>` on macOS, or
`Get-FileHash <archive> -Algorithm SHA256` in PowerShell, comparing the result
with `SHA256SUMS`. Binaries are currently unsigned and macOS builds are not
notarized, so your OS may request approval before the first launch.

For the newest changes, see [preview releases](https://github.com/i1rr/cpTerm/releases).
SSH and some archive formats still need the system tools described below.

## Build from source

Requires current Rust stable (minimum 1.100.0), Python 3.12+, CMake 3.16.4+,
a C compiler and a 256-color terminal. Windows source builds need Visual Studio
C++ tools. These build tools are not needed for the ready-to-run downloads.
The project uses the Rust 2024 language edition, which is the latest edition;
the edition year is separate from the compiler version. CI tests current stable Rust.

```sh
python3 .github/scripts/build_crypto.py --cargo build --release --locked
```

## Automated releases

Every push to `master` runs the dependency audit, formatting, Clippy and tests
on Linux, macOS and Windows, plus Linux terminal and SFTP integration checks.
Only after those pass does CI build and smoke-test all four release binaries.
It uploads every archive and checksums to a draft, then publishes the complete
release with generated notes. Pull requests and scheduled audits never publish.

Each push runs its checks independently. Release uploads are queued so concurrent
builds cannot overwrite one another. A late build of an older version keeps the
newer stable release as the default download.

The first passing push for a new `Cargo.toml` version publishes `v<version>`
as the latest stable release. Further pushes with that version publish uniquely
tagged `v<version>-dev.<run-id>` previews without changing the stable download.
Reruns preserve published assets and can finish an interrupted draft upload.
To ship the next stable release, bump the package version in `Cargo.toml` and
its local package entry in `Cargo.lock` before pushing. No manual tagging,
personal access token or AI API key is required.

## Dependency security

Local copies walk open directory handles and reject source and destination
links. File contents are staged in the opened destination directory and
published only after copying succeeds, so replacing a directory pathname
cannot redirect a later write. Windows copies preserve alternate data streams,
including download origin information, and file attributes.

Builds use the reviewed versions and registry checksums in `Cargo.lock` with
`--locked`. Dependency updates have a three-day publication cooldown configured
in `.cargo/config.toml` (requires Cargo 1.100+), giving newly published releases
time to be inspected before adoption. This delay applies to version resolution,
not builds of existing locked versions. A targeted urgent security update can
override it after review; the lockfile and advisory audit must still be checked.

CI checks every locked dependency against OSV on every push, pull request
and daily scheduled audit. All advisories block releases without exceptions.
`chrono` is absent from the complete dependency tree. File timestamps use
`std::time`; the existing `time` dependency handles local calendar formatting.
SSH/SFTP uses the upstream `ssh2` and libssh2 libraries without private forks.
The build helper downloads a hash-verified, unmodified LibreSSL release and
links it statically. Native libssh2, LibreSSL and zlib source revisions are
recorded in `.github/scripts/native_sources.json` and checked against OSV too;
native binding updates require a source review. The older `openssl-src` bundle
and private Cargo patches are rejected by the audit. A clean advisory scan
cannot establish that a package is free from unknown vulnerabilities or malicious code.

## Usage

```sh
cpt                       # restore last session
cpt /path/to/dir          # set left pane
cpt /left /right          # set both panes
cpt --debug               # write log to cpt.log
```

## Archive extraction

cpTerm checks every member before creating output files. It extracts regular
files and directories, merges existing directories, and preserves existing
files. It rejects traversal paths, links and special files. RAR, 7z and less
common ZIP codecs use the system's libarchive tar reader. On Linux, install
`bsdtar` (the `libarchive-tools` package on Debian and Ubuntu) for those formats.

An extraction can contain up to 10,000 entries, including implicit directories.
Its expanded contents can total up to 200 times the archive's size, with an
8 MiB minimum allowance and a 1 GiB maximum. cpTerm stages the contents in
temporary storage and reports a limit error before writing to the destination.

## SSH

SSH uses OpenSSH's `ssh-keygen` and your `~/.ssh/known_hosts`. For a new
server, first verify its host fingerprint with the administrator and record
the verified key using OpenSSH. Unknown, changed and revoked keys are
rejected before authentication. Ed25519 and ECDSA keys and password login
are supported; RSA and host certificates are disabled.

Uploads and downloads require a new destination filename. Remote text previews
are read-only and limited to 64 KiB; download larger files to view them locally.
An upload appears under its final name after the server confirms the file is
closed. If a connection drops, retry the same filename. A hidden
`.cpt-upload-*.part` file may remain on the server after a disconnect.

## Keybindings

| Key | Action |
|-----|--------|
| `F1` | Help |
| `F2` | Rename |
| `F3` | View in `$PAGER` |
| `F4` | New file or directory |
| `F5` | Copy to other pane |
| `F6` | Move to other pane |
| `F7` | New directory |
| `F8` / `Del` | Delete |
| `Tab` | Switch pane |
| `Enter` | Enter dir / open file in editor |
| `Space` / `Insert` | Toggle selection |
| `Ctrl+A` | Select all (toggle) |
| Ctrl+R in editor | Write a unique recovery copy alongside the original, keeping edits open |
| `Ctrl+F` | Quick filter or editor regex search. Enter finds next, Up finds previous, Esc closes search |
| `Ctrl+B` | Bookmarks panel |
| `Alt+F1` / `Alt+F2` | Drives panel (left / right pane) |
| `Ctrl+\` | Drives panel (active pane) |
| `Ctrl+T` | Theme editor |
| `Ctrl+O` | SSH connect dialog |
| `Ctrl+Z` | Minimize / restore task window |
| `Ctrl+Q` | Quit |

While filtering, copy, move and delete use visible selections only. Confirmations
show sample names and the number excluded. Clear the filter with Esc to include
hidden selections. Ctrl+A toggles the visible entries.

Type any printable character in normal mode to open an inline command line.
`cd <path>` navigates the active pane. Other commands run through the system shell in local panes.

## Configuration

Files are managed by [confy] and stored per platform:

| Platform | Path |
|----------|------|
| Linux | `~/.config/cpt/ (or $XDG_CONFIG_HOME/cpt/)` |
| macOS | `~/Library/Application Support/rs.cpt/` |
| Windows | `%APPDATA%\cpt\config\` |

| File | Contents |
|------|----------|
| `cpt.toml` | Last directories, active pane, theme |
| `bookmarks.toml` | Saved bookmarks |
| `themes/<name>.toml` | Custom themes (26 color fields) |
| `cpt.log` | Session warnings and errors; `--debug` also records diagnostics |

## License

MIT

[confy]: https://crates.io/crates/confy

### Verifying downloads

For builds produced by the current workflow, download the archive and SHA256SUMS from the same release.
Check the archive hash, then use the GitHub CLI to verify provenance. Replace ARCHIVE with its filename.

~~~sh
gh attestation verify ARCHIVE --repo i1rr/cpTerm
~~~

The attestation covers the archive bytes. BUILD.json identifies the source revision and target.
The included sbom.cdx.json lists target-specific Cargo dependencies, including build dependencies,
and the reviewed native library revisions. System programs are outside this inventory.
F3 uses PAGER or the platform default (less on Unix and more on Windows).
SSH needs ssh-keygen. Some archive formats use system decoders such as bsdtar, bzip2 or xz.

### Reviewing dependency changes

Keep the three-day registry delay. Compare Cargo.lock and the per-target dependency trees.
For each new package or owner change, record the upstream repository, publisher and license.
Review build scripts, procedural macros and changes to native bindings before compiling.
Update the native source inventory and third-party notices together. Run both advisory and
registry checks, the archive corpus and the platform checks before releasing.
