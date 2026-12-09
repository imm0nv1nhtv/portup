# gentoo-update

An update notifier and helper for Gentoo Linux. It puts a tray icon in your
panel (built for KDE Plasma 6 on Wayland, and works with any
StatusNotifierItem host) that shows when Portage or Flatpak updates, Gentoo
news or security advisories (GLSAs) are waiting. One click opens a terminal
that walks through a full update step by step: news first, then `@world`,
then the clean-up chores the Handbook recommends afterwards.

The program never asks for, stores or handles a password. Commands that need
root run through `sudo` in your terminal, and each one is printed before it
runs. The only thing that runs unattended as root is an optional systemd
timer that syncs the repositories, and it never installs anything.

## Features

| Command | What it does |
|---|---|
| `gentoo-update check` | Lists pending updates without changing anything: Portage upgrades, new dependencies, rebuilds and downgrades (from `emerge -puDN --with-bdeps=y @world`), Flatpak updates (system and user), unread news, GLSAs affecting the system, and `._cfg*` files waiting for `dispatch-conf`. Blockers, masked packages, required USE/keyword/license changes and circular dependencies show up as "needs attention" instead of failing the check. The result is saved to `$XDG_STATE_HOME/gentoo-update/state.json`. |
| `gentoo-update list` | Shows the result of the last check (in a pager on a terminal). |
| `gentoo-update update [--dry-run]` | The interactive full update (see [The update steps](#the-update-steps)). |
| `gentoo-update clean [--dry-run]` | `eclean-dist --deep` and `eclean-pkg --deep`, each previewed with `--pretend` first, then `flatpak uninstall --unused`; prints sizes before and after. |
| `gentoo-update status` | One screen with the last check, the age of the Portage tree, the sync timer, the last `@world` update, and whether a reboot is needed. |
| `gentoo-update news` | Unread news in a pager (`eselect news read new`, which marks the items as read). |
| `gentoo-update sync` | `emaint sync -a`. Root only, used by the systemd timer. As a normal user it explains this and exits with code 77. |
| `gentoo-update tray` | The tray applet. |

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
click opens the update in a terminal. The menu has *Update now*, *Check now*,
*Show pending list*, *Read news*, *Clean caches*, *Open config* and *Quit*.

The tray re-runs `check` as your user every `check_interval_minutes`, which
needs no root, and polls the state file every two seconds, so anything the
CLI does (an update, a manual check, reading news) shows up at once. It
sends a desktop notification when:

- pending updates go from none to some. The same set of updates is never
  announced twice, even across restarts; this is recorded in
  `$XDG_STATE_HOME/gentoo-update/notified.json`;
- the number of unread news items grows;
- a GLSA that was not reported before affects the system.

Only one tray runs per session: a second instance exits straight away.

## Requirements

- Gentoo with systemd, Portage, `app-portage/gentoolkit` (`glsa-check`,
  `eclean-dist`, `eclean-pkg`).
- `sudo`, with your user allowed to use it (e.g. in `wheel`).
- Optional: `sys-apps/flatpak`. Without it, the Flatpak parts are skipped.
- A terminal for the tray: Konsole by default, otherwise `$TERMINAL`, then
  `xdg-terminal-exec`.
- To build: Rust 1.89 or newer (`dev-lang/rust-bin` is enough).

## Installation

### From the local overlay ebuild (recommended)

The live ebuild is in `packaging/gentoo/app-portage/gentoo-update/`. It
builds from the Git repository and installs the binary, the systemd units,
the autostart entry and a desktop entry.

```sh
# Create a local overlay once (skip if you already have one).
sudo mkdir -p /var/db/repos/local/{metadata,profiles}
echo local | sudo tee /var/db/repos/local/profiles/repo_name
printf 'masters = gentoo\nthin-manifests = true\n' | sudo tee /var/db/repos/local/metadata/layout.conf
printf '[local]\nlocation = /var/db/repos/local\n' | sudo tee /etc/portage/repos.conf/local.conf

# Add the ebuild and its Manifest.
sudo mkdir -p /var/db/repos/local/app-portage/gentoo-update
sudo cp packaging/gentoo/app-portage/gentoo-update/* /var/db/repos/local/app-portage/gentoo-update/
sudo ebuild /var/db/repos/local/app-portage/gentoo-update/gentoo-update-9999.ebuild manifest

# A live ebuild has no keywords.
echo 'app-portage/gentoo-update **' | sudo tee /etc/portage/package.accept_keywords/gentoo-update
echo 'app-portage/gentoo-update flatpak' | sudo tee /etc/portage/package.use/gentoo-update

sudo emerge --ask app-portage/gentoo-update
```

The ebuild fetches from `https://github.com/imm0nv1nhtv/gentoo-update.git`.
To build from a local checkout instead (for example before pushing), point
git-r3 at it for that one emerge:

```sh
sudo EGIT_OVERRIDE_REPO_IMM0NV1NHTV_GENTOO_UPDATE=file:///home/you/Projects/gentoo-update \
    emerge --ask app-portage/gentoo-update
```

### By hand

```sh
cargo build --release
sudo install -Dm755 target/release/gentoo-update /usr/local/bin/gentoo-update
sudo install -Dm644 systemd/gentoo-update-sync.service systemd/gentoo-update-sync.timer \
    -t /etc/systemd/system/
install -Dm644 desktop/gentoo-update.desktop -t ~/.local/share/applications/
```

The units call `gentoo-update` by name, which systemd finds in both
`/usr/local/bin` and `/usr/bin`, so they work with either installation.

## The sync timer

`gentoo-update-sync.timer` runs `gentoo-update sync` (that is, `emaint sync
-a`) as root once a day, at a random time within an hour of midnight
(`RandomizedDelaySec=1h`), and catches up after the machine was off
(`Persistent=true`). It runs at `Nice=19` with idle I/O priority. It only
refreshes the repositories: it never installs, updates or removes packages.

```sh
sudo systemctl daemon-reload            # after installing by hand
sudo systemctl enable --now gentoo-update-sync.timer
systemctl list-timers gentoo-update-sync.timer
journalctl -u gentoo-update-sync.service
```

## Starting the tray at login

Choose one of these two:

- **XDG autostart:** the ebuild installs `/etc/xdg/autostart/gentoo-update-tray.desktop`,
  so this works with no extra steps. When installing by hand:
  `install -Dm644 desktop/gentoo-update-tray.desktop -t ~/.config/autostart/`
- **systemd user unit:** this gives restart on failure and logs in the
  journal (`journalctl --user -u gentoo-update-tray`).
  ```sh
  # by hand only: install -Dm644 systemd/gentoo-update-tray.service -t ~/.config/systemd/user/
  systemctl --user daemon-reload
  systemctl --user enable --now gentoo-update-tray.service
  ```

If both are active, the second tray notices the first and exits.

## The update steps

`gentoo-update update` asks before each step; answering *no* skips it.
Every command is printed before it runs.

| # | Step | Command(s) | Handbook / wiki |
|---|---|---|---|
| 1 | **News.** Unread items are shown in a pager before anything else, because they often describe manual steps for this very update. You confirm you have read them before the update continues. | `eselect news read new` | [Installation: Reading news items](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Base#Reading_news_items) |
| 2 | **@world.** EMERGE_DEFAULT_OPTS from make.conf applies; `--quiet` is never added. If emerge fails, you choose whether to go on. | `sudo emerge -avuDN --with-bdeps=y @world` (+ `extra_emerge_args`) | [Updating the system](https://wiki.gentoo.org/wiki/Handbook:AMD64/Working/Portage#Updating_the_system); problems: [When Portage is complaining](https://wiki.gentoo.org/wiki/Handbook:AMD64/Working/Portage#When_Portage_is_complaining) |
| 3 | **Preserved libraries.** Runs only if Portage's preserved-libs registry lists something. The registry is root-only, so it is read with `sudo -n cat`. | `sudo emerge @preserved-rebuild` | [Preserved-rebuild](https://wiki.gentoo.org/wiki/Preserved-rebuild) |
| 4 | **Kernel modules.** Runs only if a kernel package, or a package that builds kernel modules (one inheriting `linux-mod*`), changed. | `sudo emerge @module-rebuild` | [Distribution kernels: Post-install/upgrade tasks](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Kernel#Post-install/upgrade_tasks) |
| 5 | **Remove unneeded packages.** Lists them first (`emerge --pretend --depclean` as your user). Skipped if step 2 did not complete. With `depclean_always_ask = true` (the default), emerge asks again itself. | `sudo emerge --ask --depclean` | [Removing software](https://wiki.gentoo.org/wiki/Handbook:AMD64/Working/Portage#Removing_software) |
| 6 | **Configuration files.** Looks for `._cfg????_*` files under CONFIG_PROTECT (minus CONFIG_PROTECT_MASK). Root-only directories are searched with `sudo -n find`. | `sudo dispatch-conf` | [Portage tools: dispatch-conf](https://wiki.gentoo.org/wiki/Handbook:AMD64/Portage/Tools#dispatch-conf) |
| 7 | **Flatpak.** System and user installations; `flatpak` asks for confirmation itself. | `flatpak update`, `flatpak uninstall --unused` | [Flatpak](https://wiki.gentoo.org/wiki/Flatpak) |
| 8 | **Kernel and boot loader.** If a newer kernel than the running one is installed, a reboot is recommended. If `/boot/grub/grub.cfg` exists but does not mention the new kernel, you are offered to regenerate it. | `sudo grub-mkconfig -o /boot/grub/grub.cfg` | [Distribution kernels: Upgrading and cleaning up](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Kernel#Upgrading_and_cleaning_up), [Bootloader](https://wiki.gentoo.org/wiki/Handbook:AMD64/Installation/Bootloader) |
| 9 | **Programs using replaced libraries.** Scans `/proc/*/maps` for mapped files marked `(deleted)`, maps each process to its systemd unit through its cgroup, and suggests `systemctl restart` commands, applications to restart, or a reboot (for PID 1, D-Bus, logind, the display manager or the Plasma session). Other users' processes are scanned by running `sudo -n gentoo-update scan-deleted`. | suggestions only | none in the Handbook |

At the end you get a summary (reboot needed or not), and the state is
refreshed so the tray updates.

When a root-only *read* is needed (steps 3, 6, 8 and 9), the program first
runs `sudo -v` in your terminal, so any password prompt comes from sudo
itself and is visible. It then runs the read with `sudo -n`, which never
prompts.

## Configuration

`$XDG_CONFIG_HOME/gentoo-update/config.toml` (usually
`~/.config/gentoo-update/config.toml`) is created with comments on first
run. All keys are optional:

```toml
check_interval_minutes = 60     # tray re-check interval (minimum 5)
icon_style = "color"            # "color", "light" or "dark"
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
| `$XDG_STATE_HOME/gentoo-update/state.json` | CLI | Result of the last check, time of the last `@world` update |
| `$XDG_STATE_HOME/gentoo-update/notified.json` | tray | What has already been notified |
| `$XDG_RUNTIME_DIR/gentoo-update-tray.lock` | tray | Single-instance lock |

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
icon for pending updates, news shown before updating, and post-update
checks. gentoo-update is an independent project written from scratch for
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
Gentoo e.V. gentoo-update is not an official [Gentoo](https://www.gentoo.org/)
project and is not endorsed by the Gentoo Foundation or the Gentoo project.
