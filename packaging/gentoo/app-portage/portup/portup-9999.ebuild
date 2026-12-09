# Copyright 2026 imm0nv1nhtv
# Distributed under the terms of the GNU General Public License v2

EAPI=8

# Needs Rust >= 1.89 (edition 2024, File::try_lock); the cargo eclass
# already requires a newer one, so RUST_MIN_VER is not set.

inherit cargo desktop git-r3 shell-completion systemd xdg

DESCRIPTION="Update notifier and helper for Gentoo: Portage, Flatpak, news and GLSAs"
HOMEPAGE="https://github.com/imm0nv1nhtv/portup"
EGIT_REPO_URI="https://github.com/imm0nv1nhtv/portup.git"

LICENSE="GPL-3+"
# The tray icon is drawn from the Gentoo logo, embedded in the binary.
LICENSE+=" CC-BY-SA-2.5"
# Dependency crates (cargo tree -e normal): most are MIT or dual MIT/Apache;
# ksni is Unlicense, tiny-skia BSD-3-Clause, arrayref BSD-2-Clause and
# unicode-ident also carries Unicode-3.0.
LICENSE+=" BSD BSD-2 MIT Unicode-3.0 Unlicense"
SLOT="0"
IUSE="flatpak"

RDEPEND="
	app-portage/gentoolkit
	sys-apps/portage
	flatpak? ( sys-apps/flatpak )
"

QA_FLAGS_IGNORED="usr/bin/${PN}"

src_unpack() {
	git-r3_src_unpack
	# cargo_live_src_unpack runs `cargo fetch` in the current directory,
	# which is ${WORKDIR} here; Cargo.toml is in ${S}.
	pushd "${S}" >/dev/null || die
	cargo_live_src_unpack
	popd >/dev/null || die
}

src_install() {
	cargo_src_install

	# Man page and shell completions, written by the program itself.
	local bin=$(cargo_target_dir)/${PN}
	"${bin}" man > "${T}/${PN}.1" || die
	doman "${T}/${PN}.1"
	"${bin}" completions bash > "${T}/${PN}" || die
	dobashcomp "${T}/${PN}"
	"${bin}" completions zsh > "${T}/_${PN}" || die
	dozshcomp "${T}/_${PN}"
	"${bin}" completions fish > "${T}/${PN}.fish" || die
	dofishcomp "${T}/${PN}.fish"

	systemd_dounit systemd/${PN}-sync.service systemd/${PN}-sync.timer
	systemd_douserunit systemd/${PN}-tray.service

	insinto /etc/xdg/autostart
	doins desktop/${PN}-tray.desktop
	domenu desktop/${PN}.desktop

	einstalldocs
}

pkg_postinst() {
	xdg_pkg_postinst

	elog "To sync the Portage tree daily (sync only, never installs anything):"
	elog "  systemctl enable --now ${PN}-sync.timer"
	elog
	elog "The tray starts at login through /etc/xdg/autostart. To use the"
	elog "systemd user unit instead (one of the two is enough; a second"
	elog "instance exits on its own):"
	elog "  ${PN} tray --enable"
	if ! use flatpak; then
		elog
		elog "Built without USE=flatpak: Flatpak updates are skipped unless"
		elog "sys-apps/flatpak is installed."
	fi
}
