# Fork: v0.7.0 + opt-in input compatibility, artifact tracking, residency audit

This is a fork of [skuza-oss/vodka](https://github.com/skuza-oss/vodka) at tag `v0.7.0`
(`ad61e45734ef790fe2de3f16e425eb566e48fc2d`). The licence is unchanged: GPL-3.0.

Three things are added, all off unless a flag asks for them. Nothing else behaves
differently from 0.7.0.

## 1. Literal keyboard mode (`Compat`)

`bindings.ini` gets one optional key:

```ini
Compat = 1
```

or the same from the environment: `LARP_MNK_COMPAT=1` (the variable wins over the file).

With it on, keys and the on-screen caps use `bindings.ini` literally, the way 0.5.5-0.6.3
did: a key sends its own pad button instead of following the title's live pad layout, the
caps name the key that actually works, and a binding with several keys keeps every key
(`A = Enter, Space` answers to both). With it off, 0.7.0 behaviour is untouched.

Why: 0.7.0 resolves keyboard keys through the active controller layout, so a key can land on
another action's button (Shift on crouch), two dialog choices can name the same key, and a
list keeps only its first key. Upstream tracks this in issues #1304, #1202 and #1611.

Changed file: `crates/larp-hle/src/modules/gameinput/mnk.rs`.

## 2. Artifact tracking (`LARP_ARTIFACT_DIR`)

Point it at a folder and the layer writes:

| file | what |
| --- | --- |
| `hitch.csv` | one row per frame slower than `LARP_ARTIFACT_HITCH_MS` (200 ms default, 0 turns it off) |
| `frame-<n>.png` | the picture of such a frame, with `LARP_CAPTURE=<folder>` |
| `artifacts-mem.csv` | card memory and pools, once a second |
| `mark-<time>.txt` | written on **F3**, with the tail of the game log (`LARP_ARTIFACT_LOG`) |

Changed files: `crates/larp-gpu/src/artifacts.rs` (new), `cardmem.rs`,
`crates/larp-hle/src/modules/gameinput.rs` (F3).

## 3. Residency audit (`LARP_ARTIFACT_AUDIT=1`)

Checks every draw's views against the pages the host has actually committed, keeps a
per-page map in the pager, and writes `audit.csv`. It walks the views of every frame, so it
is a diagnostics switch for hunting stripes and artifacts, not something to leave on.

Changed files: `crates/larp-gpu/src/audit.rs` (new), `pager.rs`, `draw.rs`, `host.rs`,
`lib.rs`, `descriptor/stage.rs`.

## Build

Rust 1.98.1 (the pinned toolchain), MSVC x64, and `dxc` on `PATH`:

```
cargo build --profile release -p larp
```

The result is `target/release/vodka.exe`, dropped into a 0.7.0 runtime folder in place of
the stock one.

## Notes

- GPL-3.0: the modified files are listed above per commit, with the date of the change
  (13 Dec 2026). The full corresponding source is this branch.
- No game files and no third-party DLLs are part of this repository; they stay
  where their own licences put them.
- These changes are local diagnostics tools. Upstream is the place for fixes that
  everybody should get by default.
