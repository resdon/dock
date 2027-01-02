# Bundled Asset Provenance and Licensing Audit

Dock's original source code is licensed under MIT (`LICENSE`). That license
does not relicense third-party artwork. This audit records evidence for assets
in the `1.6.2` repository baseline (`06a867a7e4430e588cf6486bb157446236bc5c39`)
and the local files inspected for this review. It is an evidence inventory,
not legal advice.

## Inventory totals and release status

There are **392 graphical paths under `assets/`**: 391 SVGs and 1 PNG. The
count includes three valid symlinks. The dangling `weather-none-available.svg`
symlink present in the baseline pointed to a nonexistent file and was removed
after confirming it had no application or configuration references; it
contained no artwork to license. The source-specific records below enumerate
every remaining path by exact match, modified derivative, or local alias.

| Classification | Count | Notes |
| --- | ---: | --- |
| Verified exact content matches | 387 | 271 flag-icons, 100 Papirus, 11 Paper, 4 Adwaita, and 1 Moka path. |
| Verified modified derivative | 1 | Paper's 12th animation frame with only upstream trailing whitespace removed. |
| Verified local aliases | 3 | Weather symlinks to exact Papirus-matching local files. |
| Verified first-party artwork | 1 | Dock notification bell icon, created for the notification widget. |
| Probable source | 0 | No assets are currently classified as probable. |
| Unresolved license scope | 0 | All bundled graphical paths have an identified source and license route. |

All 392 graphical paths have an identified source and a license/attribution
route. This includes Papirus's 100 exact matches and three local aliases: the
Papirus README and `LICENSE` at the pinned revision license the icon theme as a
whole under GPL-3.0-only. Its `AUTHORS` file is retained to preserve contributor
and source credits. In issue #1049, Paper author Sam Hewitt confirms that
Papirus did not appear to reuse Paper's CC BY-SA image assets and permits
relicensing Papirus contributions provided credit is retained; Papirus then
changed its project license to GPL-3.0. The current report relies on the
upstream project-wide grant, not on visual similarity or a claim that every
icon is an original Papirus design.

`assets/svg/systray/notification-bell.svg` was created for Dock's notification
history widget in this worktree. It has no third-party source and is covered by
Dock's MIT source license; its file is included in the graphical-path total.

The root `showcase.gif` is ignored/untracked, is not part of `assets/`, and is
not included in the release package. Its provenance remains unknown, so the
README no longer embeds or references it. It is not included in the 392-path
count; the local file was left untouched.

## Method and evidence rules

- Local and upstream Git blob IDs or SHA-256 values were compared for exact
  content. Exact matches are reproducible against the immutable revisions
  named below.
- All 130 available flag-icons tags were compared. The three formerly
  unmatched flags were replaced with byte-identical files from the pinned
  `800b...` tree.
- For same-name SVG candidates, XML comparison ignored whitespace,
  `title`/`desc`/`metadata`, attribute order, and harmless path-number
  formatting. A filename or visual likeness alone was not treated as proof.
- The remaining PNG, `dialog-warning.png`, was inspected and its text chunks
  checked. It contains `Software=www.inkscape.org` and `Author=Sam Hewitt`; the
  Moka README supplies the license and attribution terms.
- The tracked asset history spans eight asset-changing commits from the initial
  import through the 1.6.2 baseline. The graphics whose source could not be
  substantiated were removed and are listed in the removal record below.

## Source search summary

The scan covered these immutable source trees. Counts show exact local files,
except for Paper, which also includes one formatting-normalized derivative;
flag history is reported separately because many local flags match older tags.

| Upstream project | Repository | Revision inspected | Local matches |
| --- | --- | --- | ---: |
| flag-icons | <https://github.com/lipis/flag-icons> | `800b69b1fdc022f14592d15ee4335d1db3b0f723` | 60 at this tree; 271 total |
| Paper Icon Theme | <https://github.com/snwh/paper-icon-theme> | `aa3e8af7a1f0831a51fd7e638a4acb077a1e5188` | 11 exact; 1 normalized derivative |
| GNOME Adwaita Icon Theme | <https://github.com/GNOME/adwaita-icon-theme> | `a71ffae0f17ad79d00a693513e0f75a00235e82f` | 4 |
| Moka Icon Theme | <https://github.com/snwh/moka-icon-theme> | `c0355ea31e5cfdb6b44d8108f602d66817546a09` | 1 |
| Papirus Icon Theme | <https://github.com/PapirusDevelopmentTeam/papirus-icon-theme> | `e37bfc3183379430e26bf46769c7e8cd715a8c10` | 100 exact; GPL-3.0-only |
| Adwaita Legacy | <https://github.com/GNOME/adwaita-icon-theme-legacy> | `700a078648fca62ba2452c50429ff89723457235` | 0 |
| Breeze Icons | <https://github.com/KDE/breeze-icons> | `09b2fd2f32c284d23bc94c802772ebb97eab5706` | 0 |
| elementary Icons | <https://github.com/elementary/icons> | `809bc78199dfc7a7d73c1d6611d2294276592bf7` | 0 |
| elementaryPlus | <https://github.com/mank319/elementaryPlus> | `2cb840bd7b1ab3d36e24660dba8b1f647f53cec3` | 0 |
| Numix Icon Theme | <https://github.com/numixproject/numix-icon-theme> | `c876b63326530034e3ac3f9cc66a13b445aca230` | 0 |
| Numix Core | <https://github.com/numixproject/numix-core> | `b6271befe63dbb78ca4e44ee0f88c4e28585da9d` | 0 |
| Tela | <https://github.com/vinceliuice/Tela-icon-theme> | `a1fffc5bfab716bd022dd228ee96fe3965cdb33d` | 0 |
| weather-icons | <https://github.com/erikflowers/weather-icons> | `bb80982bf1f43f2d57f9dd753e7413bf88beb9ed` | 0 |
| Fluent System Icons | <https://github.com/microsoft/fluentui-system-icons> | `acc9fdaa5aa29883ff9acf9b5c944c18d2eb7331` | 0 |

Zero exact matches do not establish that a source was never used; they only
mean no byte-identical files were found in those revisions. The Papirus
`AUTHORS` file records influences without assigning them to individual files;
the Papirus license decision below follows the upstream theme-wide GPL-3.0-only
grant and the related maintainer/author statements, not visual similarity.

## Verified flag-icons records

**Shared record fields for the 268 historical matches:** Upstream source is
`lipis/flag-icons`; upstream path is `flags/4x3/<stem>.svg` for the local
`assets/svg/systray/flags/<stem>.svg`; match type is **verified exact match**;
license is MIT; copyright holder is Panayiotis Lipiridis; attribution is the
upstream MIT notice (reproduced in `assets/licenses/flag-icons-MIT.txt`);
Dock changes are none; evidence is identical Git blob content; status is
**verified and license notice included**. This shared record is completed by
the following per-file mapping groups; append `.svg` to each stem.

| Exact upstream tag / commit | Local stems (each maps to `flags/4x3/<stem>.svg`) |
| --- | --- |
| `v7.6.0` / `7264def86ef4772ab40af4d6fcc78890e301ca6b` | `ai`, `arab`, `au`, `ba`, `bm`, `bo`, `bv`, `bz`, `ck`, `cn`, `dg`, `dm`, `ec`, `es`, `es-pv`, `fj`, `fk`, `gb`, `gb-nir`, `gs`, `gt`, `hk`, `hm`, `hn`, `ie`, `io`, `je`, `kp`, `kr`, `ky`, `lb`, `ml`, `mp`, `ms`, `my`, `ni`, `no`, `np`, `nu`, `nz`, `om`, `pe`, `pn`, `sh`, `sh-hl`, `sh-ta`, `sj`, `ss`, `tc`, `tr`, `tv`, `va`, `vg`, `xk` |
| `v7.7.0` / `967f886c976fa549c7dd6aeda6842da0055a6926` | `ae`, `ao`, `asean`, `bf`, `bj`, `bs`, `bw`, `by`, `cf`, `cg`, `co`, `cr`, `cx`, `de`, `dj`, `eac`, `ee`, `er`, `et`, `ga`, `gm`, `gn`, `gu`, `gy`, `hu`, `jm`, `jo`, `kg`, `km`, `kn`, `kw`, `lr`, `md`, `mh`, `mr`, `mz`, `na`, `pa`, `pg`, `pk`, `ps`, `ro`, `sb`, `sd`, `sg`, `sl`, `sy`, `tg`, `tt`, `tz`, `vc` |
| `v7.7.1` / `c342c9260f0d47225992192886e5e50f7ef6b1e1` | `bl`, `cp`, `fr`, `gf`, `gp`, `mf`, `pm`, `re`, `wf`, `yt` |
| `v7.8.0` / `02abcfbeab8f666ff7ba9080adcfb799f56f66a8` | `ca` |
| `v7.9.0` / `0b7f5e045459dcbe10dcfa81cd8d4a03d47f3499` | `ag`, `am`, `aq`, `as`, `at`, `aw`, `ax`, `az`, `be`, `bg`, `bh`, `bi`, `br`, `bt`, `cd`, `ci`, `cl`, `cm`, `cu`, `cv`, `cy`, `cz`, `dz`, `eg`, `eh`, `es-ga`, `eu`, `fm`, `fo`, `gb-eng`, `gb-sct`, `gb-wls`, `gd`, `ge`, `gg`, `gr`, `gw`, `ht`, `id`, `il`, `im`, `in`, `iq`, `ir`, `jp`, `ki`, `la`, `li`, `lk`, `lu`, `lv`, `ma`, `mc`, `mg`, `mk`, `mn`, `mt`, `mu`, `mw`, `mx`, `nc`, `nf`, `nl`, `ph`, `pl`, `pr`, `pt`, `pw`, `py`, `ru`, `se`, `si`, `sk`, `sm`, `so`, `sr`, `st`, `sx`, `sz`, `td`, `tf`, `th`, `tj`, `tk`, `tl`, `to`, `ua`, `ug`, `ve`, `vi`, `vn`, `ws`, `za`, `zm`, `zw` |
| `v7.10.0` / `a5c42303493da4afb43613011795c7910e115e0e` | `ad`, `af`, `al`, `ar`, `bb`, `bd`, `bn`, `bq`, `cc`, `cefta`, `ch`, `cw`, `dk`, `es-ct`, `fi`, `gh`, `gi`, `gl`, `gq`, `hr`, `ic`, `is`, `it`, `ke`, `kh`, `kz`, `lc`, `ls`, `lt`, `ly`, `me`, `mm`, `mo`, `mq`, `mv`, `ne`, `ng`, `nr`, `pc`, `pf`, `qa`, `rs`, `rw`, `sa`, `sc`, `sv`, `tm`, `tn`, `tw`, `um`, `un`, `us`, `uy`, `uz`, `vu`, `xx`, `ye` |

The five tag groups total 268 distinct local files. Three formerly unmatched
files were replaced with their exact `flags/4x3/` versions from the pinned
`800b69b1fdc022f14592d15ee4335d1db3b0f723` tree:

| Local file | SHA-256 of exact upstream file |
| --- | --- |
| `assets/svg/systray/flags/do.svg` | `4a6ed0a4846878a97b59035c6d28a2994e1c09fff3b4864f06bc85bcb555dc62` |
| `assets/svg/systray/flags/sh-ac.svg` | `a655c9f6e45f32f3261cdc25acb776eb742f7ad570555542ac15e3098ea79305` |
| `assets/svg/systray/flags/sn.svg` | `a964a23de92450841ffe6d9dce7b5ef8566dbb3e0f0351366cf31636e3ff4724` |

Their exact paths are `flags/4x3/do.svg`, `flags/4x3/sh-ac.svg`, and
`flags/4x3/sn.svg`. The three additions bring the total to 271 covered files;
the existing MIT notice applies.

## Verified Paper Icon Theme records

**Shared record fields for the 11 exact frames:** Source is
`snwh/paper-icon-theme`; upstream directory is
`Paper/24x24/animations/`; revision is
`aa3e8af7a1f0831a51fd7e638a4acb077a1e5188`; match type is **verified exact**;
license is Creative Commons Attribution-ShareAlike 4.0 International
(CC BY-SA 4.0); author/copyright is Sam Hewitt; attribution is “Paper Icons by
Sam Hewitt” with source and license links; Dock changes are none; evidence is
byte-identical Git blobs; status is **verified, notice and full license text
included**. Each local path maps to the identically named upstream file:

- `assets/svg/systray/network-manager/24/nm-stage01-connecting01.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting02.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting03.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting04.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting05.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting06.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting07.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting08.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting09.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting10.svg`
- `assets/svg/systray/network-manager/24/nm-stage01-connecting11.svg`

The twelfth frame is a **verified modified derivative** of
`Paper/24x24/animations/nm-stage01-connecting12.svg` at the same revision.
Only a whitespace-only line was removed to satisfy repository formatting
checks; the drawing and XML structure are otherwise unchanged. The upstream
SHA-256 is `646102c9eb4ec33a638a7e27b61114248e4781196a2253907976964a79e917a3`;
the bundled normalized file SHA-256 is
`6ea957a10ef6b233fc1ae6fc961f15526085e9f3cc9c810eca351dbd766e99c8`. The
Paper notice includes this source and the shared CC BY-SA 4.0 license applies.

## Papirus Icon Theme records

**Shared record fields for the 100 exact local SVGs below:** Source is
`PapirusDevelopmentTeam/papirus-icon-theme`, revision
`e37bfc3183379430e26bf46769c7e8cd715a8c10`; match type is **verified exact**;
Dock changes are none; evidence is identical Git blob content. The upstream
README and `LICENSE` at this revision declare GNU GPL version 3 for the entire
Papirus icon theme. The audit records this project-wide grant as
`GPL-3.0-only`; it does not claim that all artwork originated with Papirus.
Papirus `AUTHORS` retains influence and contributor credits. In [Papirus issue
#1049](https://github.com/PapirusDevelopmentTeam/papirus-icon-theme/issues/1049),
Paper author Sam Hewitt says Papirus did not appear to reuse Paper's CC BY-SA
image assets and permits Papirus to relicense his contributions provided
credit is retained; Papirus subsequently changed its project license in commit
`2696de6c2142cb01fdf4e7896e06a9a7d4ad5a2c`. The full GPL text, upstream
`AUTHORS`, and this evidence notice are included in source, binary, and Arch
package distributions. The three local aliases target files covered by the
same Papirus license route.

Each local path maps to every listed exact upstream file in the pinned tree:

| Local file | Exact upstream file(s) |
| --- | --- |
| `assets/svg/desktop/folder-yellow.svg` | `Papirus/32x32/places/folder-yellow.svg` |
| `assets/svg/desktop/user-trash.svg` | `Papirus/32x32/places/user-trash.svg` |
| `assets/svg/user/avatar-default.svg` | `Papirus/32x32/status/avatar-default.svg` |
| `assets/svg/systray/bluetooth.svg` | `Papirus/22x22/devices/bluetooth.svg` |
| `assets/svg/systray/audio-volume-high-danger.svg` | `Papirus/32x32/status/audio-volume-high-danger.svg` |
| `assets/svg/systray/audio-volume-high-warning.svg` | `Papirus/32x32/status/audio-volume-high-warning.svg` |
| `assets/svg/systray/audio-volume-high.svg` | `Papirus/32x32/status/audio-volume-high.svg` |
| `assets/svg/systray/audio-volume-low.svg` | `Papirus/32x32/status/audio-volume-low.svg` |
| `assets/svg/systray/audio-volume-medium.svg` | `Papirus/32x32/status/audio-volume-medium.svg` |
| `assets/svg/systray/audio-volume-muted.svg` | `Papirus/32x32/status/audio-volume-muted.svg` |
| `assets/svg/systray/network-mobile-available.svg` | `Papirus/32x32/status/network-mobile-available.svg` |
| `assets/svg/systray/network-mobile-off.svg` | `Papirus/32x32/status/network-mobile-off.svg` |
| `assets/svg/systray/network-mobile-on.svg` | `Papirus/32x32/status/network-mobile-on.svg` |
| `assets/svg/systray/network-unavailable.svg` | `Papirus/32x32/status/network-unavailable.svg` |
| `assets/svg/systray/network-wired-activated-limited.svg` | `Papirus/32x32/status/network-wired-activated-limited.svg` |
| `assets/svg/systray/network-wired-activated-locked.svg` | `Papirus/32x32/status/network-wired-activated-locked.svg` |
| `assets/svg/systray/network-wired-available.svg` | `Papirus/32x32/status/network-wired-available.svg` |
| `assets/svg/systray/network-wireless-disconnected.svg` | `Papirus/32x32/status/network-wireless-disconnected.svg` |
| `assets/svg/systray/audio-widget/audio-input-microphone.svg` | `Papirus/48x48/apps/deepin-voice-note.svg`; `Papirus/48x48/devices/audio-input-microphone.svg` |
| `assets/svg/systray/volume-widget/icloud.svg` | `Papirus/48x48/apps/icloud.svg` |
| `assets/svg/systray/audio-widget/audio-card.svg` | `Papirus/48x48/apps/jockey.svg`; `Papirus/48x48/devices/audio-card.svg` |
| `assets/svg/buttons/changes-prevent.svg` | `Papirus/48x48/apps/preferences-desktop-user-password.svg`; `Papirus/48x48/status/changes-prevent.svg` |
| `assets/svg/systray/cpu.svg` | `Papirus/48x48/apps/yast-hwinfo.svg`; `Papirus/48x48/devices/cpu.svg` |
| `assets/svg/systray/audio-widget/audio-speakers.svg` | `Papirus/48x48/apps/yast-sound.svg`; `Papirus/48x48/devices/audio-speakers.svg` |
| `assets/svg/systray/audio-widget/audio-headphones.svg` | `Papirus/48x48/devices/audio-headphones.svg` |
| `assets/svg/systray/audio-speaker-left-side-testing.svg` | `Papirus/48x48/devices/audio-speaker-left-side-testing.svg` |
| `assets/svg/systray/audio-widget/audio-speaker-left-side-testing.svg` | `Papirus/48x48/devices/audio-speaker-left-side-testing.svg` |
| `assets/svg/systray/audio-speaker-left-side.svg` | `Papirus/48x48/devices/audio-speaker-left-side.svg` |
| `assets/svg/systray/audio-widget/audio-speaker-left-side.svg` | `Papirus/48x48/devices/audio-speaker-left-side.svg` |
| `assets/svg/systray/network-server.svg` | `Papirus/48x48/devices/network-server.svg` |
| `assets/svg/buttons/emblem-synchronizing.svg` | `Papirus/48x48/emblems/emblem-synchronizing.svg` |
| `assets/svg/buttons/emblem-system.svg` | `Papirus/48x48/emblems/emblem-system.svg` |
| `assets/svg/buttons/vcs-added.svg` | `Papirus/48x48/emblems/vcs-added.svg` |
| `assets/svg/buttons/vcs-conflicting.svg` | `Papirus/48x48/emblems/vcs-conflicting.svg` |
| `assets/svg/buttons/vcs-normal.svg` | `Papirus/48x48/emblems/vcs-normal.svg` |
| `assets/svg/buttons/vcs-removed.svg` | `Papirus/48x48/emblems/vcs-removed.svg` |
| `assets/svg/buttons/vcs-update-required.svg` | `Papirus/48x48/emblems/vcs-update-required.svg` |
| `assets/svg/buttons/changes-allow.svg` | `Papirus/48x48/status/changes-allow.svg` |
| `assets/svg/weather/weather-clear-night.svg` | `Papirus/48x48/status/weather-clear-night.svg` |
| `assets/svg/weather/weather-clear-wind-night.svg` | `Papirus/48x48/status/weather-clear-wind-night.svg` |
| `assets/svg/weather/weather-clear-wind.svg` | `Papirus/48x48/status/weather-clear-wind.svg` |
| `assets/svg/weather/weather-clear.svg` | `Papirus/48x48/status/weather-clear.svg` |
| `assets/svg/weather/weather-clouds-night.svg` | `Papirus/48x48/status/weather-clouds-night.svg` |
| `assets/svg/weather/weather-clouds-wind-night.svg` | `Papirus/48x48/status/weather-clouds-wind-night.svg` |
| `assets/svg/weather/weather-clouds-wind.svg` | `Papirus/48x48/status/weather-clouds-wind.svg` |
| `assets/svg/weather/weather-clouds.svg` | `Papirus/48x48/status/weather-clouds.svg` |
| `assets/svg/weather/weather-few-clouds-night.svg` | `Papirus/48x48/status/weather-few-clouds-night.svg` |
| `assets/svg/weather/weather-few-clouds-wind-night.svg` | `Papirus/48x48/status/weather-few-clouds-wind-night.svg` |
| `assets/svg/weather/weather-few-clouds-wind.svg` | `Papirus/48x48/status/weather-few-clouds-wind.svg` |
| `assets/svg/weather/weather-few-clouds.svg` | `Papirus/48x48/status/weather-few-clouds.svg` |
| `assets/svg/weather/weather-freezing-rain.svg` | `Papirus/48x48/status/weather-freezing-rain.svg` |
| `assets/svg/weather/weather-hail.svg` | `Papirus/48x48/status/weather-hail.svg` |
| `assets/svg/weather/weather-many-clouds-wind.svg` | `Papirus/48x48/status/weather-many-clouds-wind.svg` |
| `assets/svg/weather/weather-many-clouds.svg` | `Papirus/48x48/status/weather-many-clouds.svg` |
| `assets/svg/weather/weather-mist.svg` | `Papirus/48x48/status/weather-mist.svg` |
| `assets/svg/weather/weather-showers-day.svg` | `Papirus/48x48/status/weather-showers-day.svg` |
| `assets/svg/weather/weather-showers-night.svg` | `Papirus/48x48/status/weather-showers-night.svg` |
| `assets/svg/weather/weather-showers-scattered-day.svg` | `Papirus/48x48/status/weather-showers-scattered-day.svg` |
| `assets/svg/weather/weather-showers-scattered-night.svg` | `Papirus/48x48/status/weather-showers-scattered-night.svg` |
| `assets/svg/weather/weather-showers-scattered.svg` | `Papirus/48x48/status/weather-showers-scattered.svg` |
| `assets/svg/weather/weather-showers.svg` | `Papirus/48x48/status/weather-showers.svg` |
| `assets/svg/weather/weather-snow-rain.svg` | `Papirus/48x48/status/weather-snow-rain.svg` |
| `assets/svg/weather/weather-snow-scattered-day.svg` | `Papirus/48x48/status/weather-snow-scattered-day.svg` |
| `assets/svg/weather/weather-snow-scattered-night.svg` | `Papirus/48x48/status/weather-snow-scattered-night.svg` |
| `assets/svg/weather/weather-snow-scattered.svg` | `Papirus/48x48/status/weather-snow-scattered.svg` |
| `assets/svg/weather/weather-snow.svg` | `Papirus/48x48/status/weather-snow.svg` |
| `assets/svg/weather/weather-storm-day.svg` | `Papirus/48x48/status/weather-storm-day.svg` |
| `assets/svg/weather/weather-storm-night.svg` | `Papirus/48x48/status/weather-storm-night.svg` |
| `assets/svg/weather/weather-storm.svg` | `Papirus/48x48/status/weather-storm.svg` |
| `assets/svg/apps/GPU_Viewer.svg` | `Papirus/64x64/apps/GPU_Viewer.svg` |
| `assets/svg/apps/cpu-x.svg` | `Papirus/64x64/apps/cpu-x.svg` |
| `assets/svg/devices/printer.svg` | `Papirus/64x64/apps/cups.svg`; `Papirus/64x64/devices/printer.svg` |
| `assets/svg/devices/media-flash-memory-stick.svg` | `Papirus/64x64/apps/org.xfce.volman.svg`; `Papirus/64x64/devices/media-flash-memory-stick.svg` |
| `assets/svg/apps/pac.svg` | `Papirus/64x64/apps/pac.svg` |
| `assets/svg/devices/input-mouse.svg` | `Papirus/64x64/apps/preferences-desktop-peripherals.svg`; `Papirus/64x64/devices/input-mouse.svg` |
| `assets/svg/systray/network-wired.svg` | `Papirus/64x64/apps/preferences-system-network.svg`; `Papirus/64x64/devices/network-wired.svg` |
| `assets/svg/apps/utilities-terminal.svg` | `Papirus/64x64/apps/utilities-terminal.svg` |
| `assets/svg/devices/cpu.svg` | `Papirus/64x64/apps/yast-hwinfo.svg`; `Papirus/64x64/devices/cpu.svg` |
| `assets/svg/devices/camera-web.svg` | `Papirus/64x64/devices/camera-web.svg` |
| `assets/svg/devices/drive-multidisk.svg` | `Papirus/64x64/devices/drive-multidisk.svg` |
| `assets/svg/devices/gnome-dev-memory.svg` | `Papirus/64x64/devices/gnome-dev-memory.svg` |
| `assets/svg/devices/input-gaming.svg` | `Papirus/64x64/devices/input-gaming.svg` |
| `assets/svg/devices/input-keyboard.svg` | `Papirus/64x64/devices/input-keyboard.svg` |
| `assets/svg/devices/media-flash.svg` | `Papirus/64x64/devices/media-flash.svg` |
| `assets/svg/systray/network-wireless.svg` | `Papirus/64x64/devices/network-wireless.svg` |

The desktop MIME icons were copied from this same pinned theme tree. For
upstream MIME aliases, the local SVG contains the resolved target's artwork
rather than a fragile relative symlink; each row records both the MIME alias
and the file whose SVG content was copied.

| Local file | Papirus MIME alias and resolved SVG source |
| --- | --- |
| `assets/svg/desktop/mimetypes/application-pdf.svg` | `Papirus/48x48/mimetypes/application-pdf.svg` |
| `assets/svg/desktop/mimetypes/audio-x-generic.svg` | `Papirus/48x48/mimetypes/audio-x-generic.svg` |
| `assets/svg/desktop/mimetypes/image-x-generic.svg` | `Papirus/48x48/mimetypes/image-x-generic.svg` |
| `assets/svg/desktop/mimetypes/video-x-generic.svg` | `Papirus/48x48/mimetypes/video-x-generic.svg` |
| `assets/svg/desktop/mimetypes/text-x-generic.svg` | `Papirus/48x48/mimetypes/text-x-generic.svg` |
| `assets/svg/desktop/mimetypes/text-x-script.svg` | `Papirus/48x48/mimetypes/text-x-script.svg` |
| `assets/svg/desktop/mimetypes/application-x-bittorrent.svg` | `Papirus/48x48/mimetypes/application-x-bittorrent.svg` |
| `assets/svg/desktop/mimetypes/application-msword.svg` | `Papirus/48x48/mimetypes/application-msword.svg` → `Papirus/48x48/mimetypes/x-office-document.svg` |
| `assets/svg/desktop/mimetypes/application-vnd.ms-excel.svg` | `Papirus/48x48/mimetypes/application-vnd.ms-excel.svg` → `Papirus/48x48/mimetypes/application-msexcel.svg` → `Papirus/48x48/mimetypes/x-office-spreadsheet.svg` |
| `assets/svg/desktop/mimetypes/application-vnd.ms-powerpoint.svg` | `Papirus/48x48/mimetypes/application-vnd.ms-powerpoint.svg` → `Papirus/48x48/mimetypes/application-mspowerpoint.svg` → `Papirus/48x48/mimetypes/x-office-presentation.svg` |
| `assets/svg/desktop/mimetypes/font-x-generic.svg` | `Papirus/48x48/mimetypes/font-x-generic.svg` → `Papirus/48x48/apps/kfontview.svg` → `Papirus/48x48/apps/preferences-desktop-font.svg` |
| `assets/svg/desktop/mimetypes/application-x-archive.svg` | `Papirus/48x48/mimetypes/application-x-archive.svg` → `Papirus/48x48/apps/ark.svg` |
| `assets/svg/desktop/mimetypes/application-x-executable.svg` | `Papirus/48x48/mimetypes/application-x-executable.svg` → `Papirus/48x48/apps/application-default-icon.svg` |
| `assets/svg/desktop/mimetypes/application-x-generic.svg` | `Papirus/48x48/mimetypes/application-x-generic.svg` → `Papirus/48x48/mimetypes/application-x-zerosize.svg` |
| `assets/svg/desktop/mimetypes/application-x-cd-image.svg` | `Papirus/48x48/mimetypes/application-x-cd-image.svg` → `Papirus/48x48/mimetypes/application-x-iso.svg` |

The baseline's preliminary mapping of
`assets/svg/weather/weather-none-available.svg` to Papirus
`stock_dialog-question.svg` was **not verified**: the local path was a dangling
symlink to absent `dialog-question.svg`, so there were no local bytes to
compare. The unused broken symlink was removed from the current asset tree.

## Verified GNOME Adwaita records

**Shared record fields:** Source is `GNOME/adwaita-icon-theme`, revision
`a71ffae0f17ad79d00a693513e0f75a00235e82f`; all four files are **verified exact**,
unchanged Git blobs. Upstream `COPYING` permits LGPL-3.0 or CC BY-SA 3.0 US;
this package selects CC BY-SA 3.0 US for these icons. The upstream
statement requires the credit “GNOME Project” and asks for a link to
<https://www.gnome.org> where available; it does not identify individual
authors per icon. The statement and canonical license URI are installed; the
source itself provides the URI as its license copy mechanism.

| Local file | Exact upstream file |
| --- | --- |
| `assets/svg/buttons/applications-system-symbolic.svg` | `Adwaita/symbolic/categories/applications-system-symbolic.svg` |
| `assets/svg/systray/volume-widget/drive-harddisk.svg` | `Adwaita/scalable/devices/drive-harddisk.svg` |
| `assets/svg/systray/audio-widget/audio-speaker-muted.svg` | `Adwaita/symbolic/status/audio-volume-muted-symbolic.svg` |
| `assets/svg/systray/audio-widget/audio-microphone-muted.svg` | `Adwaita/symbolic/status/microphone-sensitivity-muted-symbolic.svg` |

The new files are unchanged upstream SVGs. Their SHA-256 values are `1bdd8feed993a909ba1120f51726cb9a89879251b8bbb49fedf4bf2899ad4a1a` and `88c9d7fdf41139ab551f44cfc95f8e166b273a82690dd0e3ac5e98510ec12b13`, respectively.

## Verified Moka Icon Theme record

| Field | Record for `assets/svg/gui/dialog-warning.png` |
| --- | --- |
| Upstream source/file | Moka Icon Theme, `Moka/16x16/status/dialog-warning.png`, revision `c0355ea31e5cfdb6b44d8108f602d66817546a09`: <https://github.com/snwh/moka-icon-theme/tree/c0355ea31e5cfdb6b44d8108f602d66817546a09/Moka/16x16/status>. |
| Match type | Verified exact content match. |
| License | Creative Commons Attribution-ShareAlike 4.0 International (CC BY-SA 4.0), as stated for Moka icon assets in the README at the same revision. |
| Copyright/attribution | Upstream requests: “Moka Icons” by Sam Hewitt, with links to <http://snwh.org/moka> and <http://samuelhewitt.com/>. |
| Changes/evidence | No changes; local and upstream SHA-256 are both `4034d450f76cd6fdfc38ea9d8c16ca26b0e639df91afdaab156c89c5d1fa9f73`. PNG metadata also names Sam Hewitt, but the upstream README supplies the license and attribution terms. |
| Status | Verified source and license; attribution notice included. The full CC BY-SA 4.0 text is shared with the Paper license copy. |

## Removed unused or invalid assets

Eighteen graphics without a verified source were removed after confirming there
were no references in current code, configuration, or packaging: the 11 files
under `assets/bluetooth/`, two files under `assets/svg/apps/`, and five files
under `assets/svg/gui/`. The invalid `nm-stage01-connecting12.svg` Rust source
payload was replaced with the exact twelfth Paper animation frame; the Rust
logic already exists in compiled source modules. These changes do not remove
runtime-used assets or code functionality.

## Local weather aliases

These three paths are symlinks, not separate artwork. Each points to a local
file that is an exact Papirus match in the mapping above and is covered by the
same GPL-3.0-only license route.

| Local alias | Local target | Corresponding Papirus target |
| --- | --- | --- |
| `assets/svg/weather/weather-fog.svg` | `weather-mist.svg` | `Papirus/48x48/status/weather-mist.svg` |
| `assets/svg/weather/weather-overcast.svg` | `weather-many-clouds.svg` | `Papirus/48x48/status/weather-many-clouds.svg` |
| `assets/svg/weather/weather-overcast-wind.svg` | `weather-many-clouds-wind.svg` | `Papirus/48x48/status/weather-many-clouds-wind.svg` |

## Notices and packaging

| Source | Included material | Distribution behavior |
| --- | --- | --- |
| Dock source | `LICENSE` (MIT) | Installed as Dock's code license; does not cover third-party artwork. |
| GNU Unifont | `Unifont-OFL-1.1.txt` | Installed by Makefile and PKGBUILD. |
| Google Fonts | `Google-Fonts-OFL-1.1-NOTICE.txt` | Installed by Makefile and PKGBUILD; both font files declare OFL 1.1 in OpenType metadata. |
| Paper | `Paper-icons-NOTICE.txt`, `Paper-icons-CC-BY-SA-4.0.txt` | Attribution and full upstream license installed by Makefile and PKGBUILD. |
| Moka | `Moka-icons-NOTICE.txt`, `Paper-icons-CC-BY-SA-4.0.txt` | Source-specific attribution and the shared CC BY-SA 4.0 license text installed by Makefile and PKGBUILD. |
| flag-icons | `flag-icons-MIT.txt` | MIT notice installed by Makefile and PKGBUILD; covers all 271 mapped files. |
| Papirus | `Papirus-icons-NOTICE.txt`, `Papirus-GPL-3.0.txt`, `Papirus-AUTHORS.txt` | GPL-3.0-only grant, exact source mapping, and contributor/source record are included. |
| GNOME Adwaita | `GNOME-Adwaita-NOTICE.txt`, `GNOME-Adwaita-COPYING_CCBYSA3.txt` | GNOME attribution and upstream CC BY-SA 3.0 US statement/URI installed by Makefile and PKGBUILD. |
| Audit | `docs/asset-licensing.md` | Installed under `/usr/share/doc/dock`; `make dist` includes the document and all `assets/licenses/` materials. |

The Arch `license=()` array contains the identified license identifiers.
Review the Makefile and `PKGBUILD` whenever notices are added so install,
uninstall, source archives, and packages remain consistent.

## Verified Unifont files

Each local file's SHA-256 matches the corresponding official Unifont 18.0.02
`font-builds` download. The license copy is
`assets/licenses/Unifont-OFL-1.1.txt`.

| File | SHA-256 |
| --- | --- |
| `unifont-18.0.02.otf` | `0ff8da810d395c4211187c4a2dcb5e0daf93a97e175ffc68f1a96d99d622a8e7` |
| `unifont_csur-18.0.02.otf` | `3a3d006d6ee12d784dcc5f5afd444a3f894daf8e43b84a5f4c085af9c49238ff` |
| `unifont_jp-18.0.02.otf` | `64853dbcc048040433ba5d08307fe74bc7662cc39dc5e68053d62c17a3733788` |
| `unifont_t-18.0.02.otf` | `7e04b2530688a8603f335af9f104d4f093162147d997a0d4b9a2392481828458` |
| `unifont_upper-18.0.02.otf` | `3d2b61b5f5b30cd161932f5d0dd6c66a65bcb8e3a25d2430aebe21f2f875140d` |

## Other font findings

| Local file(s) | Evidence and applicable terms | Status |
| --- | --- | --- |
| `assets/fonts/PixelifySans-Bold.ttf` | OpenType metadata names Pixelify Sans Project Authors, project URL, version `1.000`, and SIL OFL 1.1; Google Fonts metadata independently marks OFL. SHA-256: `7da4a657e842e0266b1f225acfe080756e2b20df064a16edc3733a42d4789ca8`. | License and family are verified; upstream Google Fonts metadata records source commit `39df74aba80df8157546034b878e8be1eb565ced`; no byte-identical source file was established. |
| `assets/fonts/font.ttf` (Noto Serif Medium) | OpenType metadata identifies version `2.015`, weight `500`, and SIL OFL 1.1. SHA-256: `89e9a2aeb1866a991275e185bf934af83b9d5cd907e41a029e923f28f5a45372`. | License and upstream release are verified: Noto Serif v2.015, source commit `c4a321e123e4d4ff315f57f4e0adf294fe3a95be`. The local static font hash differs from both release archive TTF variants; no byte-identical upstream binary is claimed. |
| `assets/fonts/Final Draft.otf` | Metadata identified family `Final Draft`, PostScript name `FinalDraft`, and foundry `PYRS`; redistribution permission was not established. | Removed from application and distribution; Noto Serif now supplies the default typography. |

## Distribution decision

The 392 graphical paths under `assets/` have documented sources and license
routes, including the Papirus theme-wide GPL-3.0-only grant and preserved
contributor/source credits. The ignored local `showcase.gif` remains outside
the asset inventory and package, with unknown provenance; it is no longer
referenced by the README.

This is a provenance inventory, not legal advice. The bundled font licenses
are established, but the Pixelify Sans and Noto Serif binary files are not
byte-identical to their documented upstream builds and are not represented as
exact binary reproductions.
