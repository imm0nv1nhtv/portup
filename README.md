# portup

An update notifier and helper for Gentoo Linux. It puts a tray icon in your
panel (built for KDE Plasma 6 on Wayland, and works with any
StatusNotifierItem host) that shows when Portage or Flatpak updates, Gentoo
news or security advisories (GLSAs) are waiting. One click opens a terminal
that walks through a full update: the pending list and one question, news,
`@world` and Flatpak, then the clean-up chores the Handbook recommends,
each of which asks only when there is something to do.

The program never asks for, stores or handles a password. Commands that need
root run through `sudo` (or `sudo-rs`, `doas`, `run0`) in your terminal, and
each one is printed before it runs. The only thing that runs unattended as root is an optional systemd
timer that syncs the repositories, and it never installs anything.

## Features

| Command | What it does |
|---|---|
| `portup` | Same as `portup update`. |
| `portup update [--dry-run] [--live]` | The interactive full update (see [The update steps](#the-update-steps)). `--live` also rebuilds live (`-9999`) packages with `@live-rebuild`. |
| `portup check` | Lists pending updates without changing anything: Portage upgrades, new dependencies, rebuilds and downgrades (from `emerge -puDN --with-bdeps=y @world`), Flatpak updates (system and user), unread news, GLSAs affecting the system, and `._cfg*` files waiting for `dispatch-conf`. Blockers, masked packages, required USE/keyword/license changes and circular dependencies show up as "needs attention" instead of failing the check. The result is saved to `$XDG_STATE_HOME/portup/state.json`. |
| `portup list` | Shows the result of the last check (in a pager on a terminal), with the changed part of each version highlighted. Exits with 7 when nothing is pending. |
| `portup news [N]` | Lists the latest N news items (default `news_count`, 5; unread ones are always listed and tagged `[NEW]`). Pick items to read by number (`1 3`, or `0` for all); `eselect news read` shows them and marks them as read. |
| `portup clean [--dry-run]` | `eclean-dist --deep` and `eclean-pkg --deep`, previewed with `--pretend` first and confirmed with one question, then `flatpak uninstall --unused`; prints sizes before and after. |
| `portup services` | Finds services still running code from replaced libraries and offers to restart them, picked by number. |
| `portup status` | One screen with the last check, the age of the Portage tree, the sync timer, the last `@world` update, and whether a reboot is needed. |
| `portup config show\|edit\|gen [--force]` | Prints the config, opens it in `$VISUAL`/`$EDITOR` (then nano, vim, vi), or writes the commented default file. |
| `portup sync` | `emaint sync -a`. Root only, used by the systemd timer. As a normal user it explains this and exits with code 77. |
| `portup tray [--enable]` | The tray applet. `--enable` starts it at every login (`systemctl --user enable --now portup-tray.service`). |
| `portup completions <shell>` | Prints a completion script for bash, zsh, fish, elvish or PowerShell. The ebuild installs bash, zsh and fish completions and a man page. |

`-D`/`--debug` (any command) prints every external command before it runs.

`--dry-run` changes nothing. Read-only queries (`emerge --pretend`,
`eclean --pretend`, `eselect news count`...) still run so the preview is
accurate; every other command is printed as `[dry-run] would run: ...`.

### Tray icon

The icon is the Gentoo logo with a badge in the lower right corner:

| Badge | Meaning |
|---|---|
| none | Up to date |
| orange, down arrow | Updates available |
| yellow, "!" | Updates available, but emerge needs a decision from you (blocker, mask, USE change...) |
| blue, lines of text | Unread Gentoo news |
| red, shield | A GLSA affects an installed package |
| grey, cross | The last check failed |
| grey, three dots | A check is running (only shown when no other badge is) |

When several apply, the most important wins, from the bottom of this list
upwards: security, then failure, news, attention, updates. Every badge has
its own shape as well as its own colour, so they can be told apart without
relying on colour.

`icon_style` in the config picks the logo's look: `color` (the official
purple and white logo, the default), `light` (flat white, for dark panels)
or `dark` (flat dark grey, for light panels). Config changes apply as soon
as the file is saved.

The icons are drawn at run time from the official logo and sent to the
panel as images, so nothing has to be installed into an icon theme. If
drawing ever failed, the tray would fall back to Breeze icons (`update-none`,
`update-low`, `update-high`, `view-pim-news`, `security-low`,
`dialog-error`).

The tooltip lists counts by type and the time of the last check. A left
click opens the update in a terminal. The menu shows:

- the number of pending updates (click to update) and submenus listing
  them: *Portage*, *Flatpak*, and *All* when there are both. Clicking a
  package opens its homepage (the ebuild's `HOMEPAGE`, or the Flathub page).
  `tray_updates_per_page` splits long lists into pages;
- the time since the last check and until the next one;
- *Update now*, *Check now*, *Show pending list*, *Read news*,
  *Clean caches*, *Open config* and *Quit*.

With `tray_hide_when_up_to_date = true`, the tray reports itself as
"passive" while nothing needs attention. Set the entry to *Shown when
relevant* in Plasma's System Tray Settings and the icon disappears until
updates, news or advisories arrive.

The tray re-runs `check` as your user every `check_interval_minutes`, which
needs no root, and polls the state file every two seconds, so anything the
CLI does (an update, a manual check, reading news) shows up at once. It
sends a desktop notification when:

- pending updates go from none to some. The same set of updates is never
  announced twice, even across restarts; this is recorded in
  `$XDG_STATE_HOME/portup/notified.json`. A newer update notification
  replaces the previous one, and clicking it (or *Update now*) opens the
  update;
- the number of unread news items grows;
- a GLSA that was not reported before affects the system.

Only one tray runs per session: a second instance exits straight away.

## Requirements

- Gentoo with systemd, Portage, `app-portage/gentoolkit` (`glsa-check`,
  `eclean-dist`, `eclean-pkg`).
- One of `sudo`, `sudo-rs`, `doas` or `run0` that lets your user run
  commands as root. The first one installed is used, in that order, unless
  `privilege_command` names one.
- Optional: `sys-apps/flatpak`. Without it, the Flatpak parts are skipped.
- A terminal for the tray: Konsole by default, otherwise `$TERMINAL`, then
  `xdg-terminal-exec`.
- To build: Rust 1.89 or newer (`dev-lang/rust-bin` is enough).

## Installation

### From the local overlay ebuild (recommended)

The live ebuild is in `packaging/gentoo/app-portage/portup/`. It
builds from the Git repository and installs the binary, the systemd units,
the autostart entry and a desktop entry.

```sh
# Create a local overlay once (skip if you already have one).
sudo mkdir -p /var/db/repos/local/{metadata,profiles}
echo local | sudo tee /var/db/repos/local/profiles/repo_name
printf 'masters = gentoo\nthin-manifests = true\n' | sudo tee /var/db/repos/local/metadata/layout.conf
printf '[local]\nlocation = /var/db/repos/local\n' | sudo tee /etc/portage/repos.conf/local.conf

# Add the ebuild and its Manifest.
sudo mkdir -p /var/db/repos/local/app-portage/portup
sudo cp packaging/gentoo/app-portage/portup/* /var/db/repos/local/app-portage/portup/
sudo ebuild /var/db/repos/local/app-portage/portup/portup-9999.ebuild manifest

# A live ebuild has no keywords.
echo 'app-portage/portup **' | sudo tee /etc/portage/package.accept_keywords/portup
echo 'app-portage/portup flatpak' | sudo tee /etc/portage/package.use/portup

sudo emerge --ask app-portage/portup
```

The ebuild fetches from `https://github.com/imm0nv1nhtv/portup.git`.
To build from a local checkout instead (for example before pushing), point
git-r3 at it for that one emerge:

```sh
sudo EGIT_OVERRIDE_REPO_IMM0NV1NHTV_PORTUP=file:///home/you/Projects/portup \
    emerge --ask app-portage/portup
```

### By hand

```sh
cargo build --release
sudo install -Dm755 target/release/portup /usr/local/bin/portup
sudo install -Dm644 systemd/portup-sync.service systemd/portup-sync.timer \
    -t /etc/systemd/system/
install -Dm644 desktop/portup.desktop -t ~/.local/share/applications/
```

The units call `portup` by name, which systemd finds in both
`/usr/local/bin` and `/usr/bin`, so they work with either installation.

## The sync timer

`portup-sync.timer` runs `portup sync` (that is, `emaint sync
-a`) as root once a day, at a random time within an hour of midnight
(`RandomizedDelaySec=1h`), and catches up after the machine was off
(`Persistent=true`). It runs at `Nice=19` with idle I/O priority. It only
refreshes the repositories: it never installs, updates or removes packages.

```sh
sudo systemctl daemon-reload            # after installing by hand
sudo systemctl enable --now portup-sync.timer
systemctl list-timers portup-sync.timer
journalctl -u portup-sync.service
```

## Starting the tray at login

Choose one of these two:

- **XDG autostart:** the ebuild installs `/etc/xdg/autostart/portup-tray.desktop`,
  so this works with no extra steps. When installing by hand:
  `install -Dm644 desktop/portup-tray.desktop -t ~/.config/autostart/`
- **systemd user unit:** this gives restart on failure and logs in the
  journal (`journalctl --user -u portup-tray`).
  ```sh
  # by hand only: install -Dm644 systemd/portup-tray.service -t ~/.config/systemd/user/
  systemctl --user daemon-reload
  portup tray --enable        # = systemctl --user enable --now portup-tray.service
  ```

If both are active, the second tray notices the first and exits.

## The update steps

`portup update` (or plain `portup`) asks one question before changing
anything, and after that asks only when a step has something to act on.
Commands that ask by themselves (`emerge --ask`, `flatpak`) are left to do
so. Every command is printed before it runs.

| # | Step | Asks | Command(s) | Handbook / wiki |
|---|---|---|---|---|
| 1 | **Pending updates.** A fresh check (as in `portup check`) lists the Portage and Flatpak updates, with the changed part of each version highlighted, and any "needs attention" problems. With nothing to update, steps 2–3 are skipped. | *Proceed with update? [Y/n]* (no: stop, exit code 4) | `emerge -puDN --with-bdeps=y @world`, `flatpak remote-ls --updates` | |
| 2 | **News.** Only when there is unread news: the latest items are listed, unread ones tagged `[NEW]`, because they often describe manual steps for this very update. | Which items to read (Enter: none) | `eselect news read <n>` | [Installation: Reading news items](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Base#Reading_news_items) |
| 3a | **@world.** EMERGE_DEFAULT_OPTS from make.conf applies; `--quiet` is never added. If emerge fails, the update stops (exit code 5). | emerge itself (`--ask`) | `sudo emerge -avuDN --with-bdeps=y @world` (+ `@live-rebuild` with `--live`, + `extra_emerge_args`) | [Updating the system](https://wiki.gentoo.org/wiki/Handbook:AMD64/Working/Portage#Updating_the_system); problems: [When Portage is complaining](https://wiki.gentoo.org/wiki/Handbook:AMD64/Working/Portage#When_Portage_is_complaining) |
| 3b | **Preserved libraries.** Right after @world, when Portage's preserved-libs registry lists something (or cannot be read). | no | `sudo emerge @preserved-rebuild` | [Preserved-rebuild](https://wiki.gentoo.org/wiki/Preserved-rebuild) |
| 3c | **Kernel modules.** When a kernel package, or a package that builds kernel modules (one inheriting `linux-mod*`), changed. | no | `sudo emerge @module-rebuild` | [Distribution kernels: Post-install/upgrade tasks](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Kernel#Post-install/upgrade_tasks) |
| 3d | **Flatpak**, when it has updates. | flatpak itself | `flatpak update` | [Flatpak](https://wiki.gentoo.org/wiki/Flatpak) |
| 4 | **Unneeded packages**, listed with `emerge --pretend --depclean` as your user. Skipped when the Portage check failed. With `depclean_always_ask = true` (the default), emerge asks again. | *[y/N]*, when there are some | `sudo emerge --ask --depclean` | [Removing software](https://wiki.gentoo.org/wiki/Handbook:AMD64/Working/Portage#Removing_software) |
| 5 | **Unused Flatpak runtimes.** | flatpak itself, when there are some | `flatpak uninstall --unused` | |
| 6 | **Old source archives and binary packages**, listed with `--pretend` (`hide_cache_list` shows only the totals). | *[Y/n]*, when there are some | `sudo eclean-dist --deep`, `sudo eclean-pkg --deep` | [Eclean](https://wiki.gentoo.org/wiki/Eclean) |
| 7 | **Configuration files**: `._cfg????_*` files under CONFIG_PROTECT (minus CONFIG_PROTECT_MASK). | *[Y/n]*, when there are some | `sudo dispatch-conf` | [Portage tools: dispatch-conf](https://wiki.gentoo.org/wiki/Handbook:AMD64/Portage/Tools#dispatch-conf) |
| 8 | **Kernel and reboot.** If `/boot/grub/grub.cfg` exists but has no entry for the newest installed kernel, it is regenerated. If that kernel is not the running one, a reboot is offered (5-second countdown, Ctrl-C cancels). Skipped in containers. | *Reboot now? [y/N]*, when needed | `sudo grub-mkconfig -o /boot/grub/grub.cfg`, `systemctl reboot` | [Distribution kernels: Upgrading and cleaning up](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Kernel#Upgrading_and_cleaning_up), [Bootloader](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Bootloader) |
| 9 | **Services using replaced libraries**, after a Portage update. Scans `/proc/*/maps` for mapped files marked `(deleted)` and maps each process to its systemd unit through its cgroup. System and user services are listed by number; applications are named so you can restart them; PID 1, D-Bus, logind, the display manager or the Plasma session make a reboot recommended instead. | Which services to restart (Enter: none) | `sudo systemctl restart <unit>`, `systemctl --user restart <unit>` | |

At the end the state is refreshed so the tray updates. Only one update runs
at a time: a second one warns and asks *Proceed anyway? [y/N]* (no: exit
code 17).

Root-only *reads* (the preserved-libs registry, protected configuration
directories, a root-only grub.cfg, other users' processes via
`portup scan-deleted`) run through the privilege tool with its password
prompt in your terminal; only their output is captured.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Done |
| 1 | Error (the message says which) |
| 4 | You answered no to *Proceed with update?* |
| 5 | emerge failed during the update |
| 7 | `list`: nothing pending |
| 17 | Another update was running and you chose not to go on |
| 77 | `sync` run by a normal user |

## Configuration

`$XDG_CONFIG_HOME/portup/config.toml` (usually
`~/.config/portup/config.toml`) is created with comments on first
run. All keys are optional:

```toml
check_interval_minutes = 60     # tray re-check interval (minimum 5)
icon_style = "color"            # "color", "light" or "dark"
tray_hide_when_up_to_date = false
tray_updates_per_page = 0       # 0: all pending updates on one page
# privilege_command = "doas"    # "sudo", "sudo-rs", "doas" or "run0"; unset: first installed
news_count = 5                  # recent news items listed (unread ones always)
color = true                    # NO_COLOR also turns colours off
hide_cache_list = false
terminal = "konsole"            # then $TERMINAL, then xdg-terminal-exec
# terminal_args = ["-e"]        # override how the terminal is told to run a command
include_flatpak = true
run_glsa = true
depclean_always_ask = true
extra_emerge_args = []          # e.g. ["--backtrack=50"], for check and update

[notify]
updates = true
news = true
security = true
```

Unknown keys are rejected with the file name in the error, so typos don't
go unnoticed.

## Files

| Path | Written by | Contents |
|---|---|---|
| `$XDG_STATE_HOME/portup/state.json` | CLI | Result of the last check, time of the last `@world` update |
| `$XDG_STATE_HOME/portup/notified.json` | tray | What has already been notified |
| `$XDG_RUNTIME_DIR/portup-tray.lock` | tray | Single-instance lock |
| `$XDG_RUNTIME_DIR/portup-update.lock` | `update` | One update at a time |

## Development

```sh
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

Every external program goes through the `CommandRunner` trait
(`src/runner.rs`). Tests use a fake runner that replays recorded output
from `tests/fixtures/`, so they never depend on the machine's state.
Fixtures named `real-*` were captured on a Gentoo amd64 / Plasma 6 system;
`synthetic-*` fixtures are hand-written for situations that machine was not
in (blockers, slot conflicts, masks, USE changes, circular dependencies,
affected GLSAs...). The emerge output parser lives in `src/emerge.rs`.

## Inspiration

The user experience is modelled on
[Arch-Update](https://github.com/Antiz96/arch-update) by Robin Candau: a tray
icon for pending updates with the list in its menu, one question before
updating, news shown first, and post-update steps that ask only when they
have something to do. portup is an independent project written from scratch for
Gentoo's tools. It shares no code, text or icons with Arch-Update and is not
affiliated with it.

## License

The program is licensed under GPL-3.0-or-later. See [LICENSE](LICENSE).

The tray icons are built from the Gentoo "g" logo, copyright Gentoo
Foundation and Lennart Andre Rolland, licensed under
[CC BY-SA 2.5](https://creativecommons.org/licenses/by-sa/2.5/). The
adapted icons (logo plus status badges) are under the same license; see
[assets/README.md](assets/README.md).

Gentoo is a trademark of the Gentoo Foundation, Inc. and of Förderverein
Gentoo e.V. portup is not an official [Gentoo](https://www.gentoo.org/)
project and is not endorsed by the Gentoo Foundation or the Gentoo project.
