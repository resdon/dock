# Bundled Asset Licensing Audit

Dock's original source code is licensed under MIT (see the repository's
`LICENSE` file). The source-code license does not relicense third-party fonts,
icons, screenshots, or browser assets. This audit records only evidence
verified against the bundled files; unresolved assets remain a redistribution
blocker until the owner confirms the source and applicable permissions.

## Findings

| Asset(s) | Inspection result | Release status |
| --- | --- | --- |
| `assets/fonts/PixelifySans-Bold.ttf` | OpenType name metadata includes the Pixelify Sans Project Authors' copyright, the project URL, and an SIL OFL 1.1 license statement. Google Fonts metadata independently marks the family OFL. | **OFL 1.1 notice added; exact upstream binary revision is not recorded.** |
| `assets/fonts/font.ttf` | OpenType name metadata includes the Noto Project Authors' copyright, the Noto project URL, and an SIL OFL 1.1 license statement. Google Fonts metadata independently marks Noto Serif OFL. | **OFL 1.1 notice added; exact upstream binary revision is not recorded.** |
| `assets/fonts/unifont*.otf` | All five bundled OTFs are byte-identical to their named GNU Unifont 18.0.02 files from the [official release](https://unifoundry.com/pub/unifont/unifont-18.0.02/font-builds/). The upstream [`hex2otf.h` documentation](https://unifoundry.com/pub/unifont/unifont-18.0.02/doxygen/html/hex2otf_8h.html) records the copyright attribution and dual-license statement: SIL OFL 1.1 and GPL-2.0-or-later with the GNU Font Embedding Exception. Dock selects OFL 1.1; attribution and the license are installed with the assets. | **Verified for unchanged Unifont binaries; see hashes below.** |
| `assets/fonts/Final Draft.otf` | Font metadata identifies family `Final Draft`, PostScript name `FinalDraft`, and foundry `PYRS`; no applicable redistribution permission was found. | **Removed from application and distribution; the existing bundled Noto Serif font now supplies the default typography.** |
| `assets/svg/systray/flags/us.svg` | Byte-identical to `lipis/flag-icons` at revision `800b69b1fdc022f14592d15ee4335d1db3b0f723`. | **MIT notice included; SHA-256 recorded below.** |
| Other files in `assets/svg/systray/flags/` | Sampled `gb.svg`, `de.svg`, `jp.svg`, `arab.svg`, and `asean.svg` do not match that current upstream revision. | **Unresolved; the U.S. flag match does not establish provenance or terms for the collection.** |
| `assets/svg/systray/network-manager/24/nm-stage01-connecting01.svg` through `...11.svg` | All 11 files match the corresponding Paper Icon Theme files byte-for-byte at revision `aa3e8af7a1f0831a51fd7e638a4acb077a1e5188`. | **CC BY-SA 4.0 attribution notice included.** |
| `assets/svg/systray/network-manager/24/nm-stage01-connecting12.svg` and other bundled SVG/icon collections | Frame 12 does not match the checked Paper revision; remaining collections have no complete, verified source inventory. | **Unresolved; do not infer a license from neighboring files.** |

The repository contains 366 bundled SVG files. This review established exact
upstream matches for `us.svg` and the 11 Paper animation frames only; source
and redistribution terms for the other 354 SVGs have not been established.
The complete icon/SVG asset set therefore remains a redistribution blocker.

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

## Additional verified asset fingerprints

| File | SHA-256 |
| --- | --- |
| `PixelifySans-Bold.ttf` | `7da4a657e842e0266b1f225acfe080756e2b20df064a16edc3733a42d4789ca8` |
| `font.ttf` (Noto Serif) | `89e9a2aeb1866a991275e185bf934af83b9d5cd907e41a029e923f28f5a45372` |
| `assets/svg/systray/flags/us.svg` | `e7be4240cf57987926673708f09233be1ab6bdf35acc7b86bd32a263f197a2a7` |

The Google Fonts notice is `assets/licenses/Google-Fonts-OFL-1.1-NOTICE.txt`;
the Paper attribution is `assets/licenses/Paper-icons-NOTICE.txt`; and the
flag-icons MIT text is `assets/licenses/flag-icons-MIT.txt`. The license files
and notices are installed under `/usr/share/licenses/dock` by the Makefile and
the Arch package recipe.

This is an evidence inventory, not legal advice. Byte identity establishes the
Unifont source, but a matching family name alone does not establish the license
of other files. Before publishing a binary archive or package, resolve the
remaining flag and SVG/icon provenance gaps.
