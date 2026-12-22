# rustdisk brand notes

rustdisk is a Windows tool that shows what fills a disk and removes old git worktrees and build folders. It has no network. It belongs to the same family as Dusk and shares its palette and type.

## The mark

A tile map of three tiles. The two cool tiles are what stays, the small warm one is the space you get back. It reads as one shape at 16 px and works in one colour.

| File | Use |
| --- | --- |
| `mark.svg` | Symbol in colour, for dark backgrounds |
| `mark-mono.svg` | Symbol in `currentColor`, for any single-colour use |
| `wordmark.svg` | The name set in Geist 600, outlined |
| `lockup.svg` | Symbol and name side by side |
| `icon.svg` | App icon master |
| `icon-small.svg` | Heavier cut without a background, for 16 to 48 px |
| `icon.ico` | Exe and window icon, 16 to 256 px |
| `icon-256.png`, `icon-1024.png` | Store and README use |
| `github-banner.png` | Social preview, 1280 x 640 |
| `readme-header.png` | README header, 1600 x 500 |
| `screenshot-*.png` | The app with made-up demo data (`RUSTDISK_DEMO=1`) |

## Colours

| Role | Hex |
| --- | --- |
| Paper | `#0B0D12` |
| Surface | `#1A1E27` |
| Ink | `#EEF0F4` |
| Ink soft | `#B4BAC6` |
| Muted | `#8E95A3` |
| Glow (the one accent) | `#8FA2FF` |
| Brand | `#2B3A8C` |
| Warm | `#F0B26B` |
| Red (worktrees, delete) | `#F07A7A` |

In the interface Warm marks build folders and Red marks worktrees and delete actions.

## Type

Geist for words, 600 for names and titles with -0.03em tracking on large sizes. Geist Mono for numbers in graphics. The app itself draws with Segoe UI, which ships with Windows.

## Clear space and size

- Keep a margin of half the symbol height on every side of the mark and the lockup.
- Minimum size: symbol 16 px, lockup 96 px wide, wordmark 48 px wide.
- Below 64 px use `icon-small.svg` or the small sizes in `icon.ico`.

## Do not

- Do not swap the colours of the tiles or make more than one tile warm.
- Do not add a gradient, an outline or a fourth tile to the mark.
- Do not set the name in another typeface or with a capital letter.
- Do not place the colour mark on a light background. Use the mono mark in Paper instead.
