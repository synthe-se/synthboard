# Provenance

Every external item that enters this repository is logged here, so that what the Apache-2.0 code ships with, and may publish, is known.

## Data

| Source | Licence | Local path | Revision | Use |
|---|---|---|---|---|
| HeliBoard gesture data, codeberg.org/eclexic/heliboard-gesture-data | CC BY-SA 4.0 | `data/raw/heliboard-gesture-data` | `7d39bc9831d088192e133dae9ea6cd2a6127bae4` | Optional benchmark. Nothing shipped comes from it |
| swipe.futo.org, huggingface.co/datasets/futo-org/swipe.futo.org | MIT | `data/raw/swipe.futo.org` | `d71bf5fd7f45b3e7c2ed2d76a21b0dbd3b4ba566` | Train and test |
| Android LatinIME word lists, android.googlesource.com/platform/packages/inputmethods/LatinIME, `dictionaries/` | Apache-2.0 | `data/raw/aosp` | `127336e9f29d69607eab55982324b210279ae8c5` | `lexicon.csv`: the English list as it is, and the French words with their first weights |
| YouTube-Commons, huggingface.co/datasets/PleIAs/YouTube-Commons | CC BY 4.0, from videos under YouTube's CC BY licence | `data/raw/youtube-commons` (text, and the channels to credit) | `9addbabbfcd7409acbcd11a3b59ec2aef6da7eb0`, the shards `tools/fetch-corpora.py` names, untranslated transcripts only | `lexicon.csv`: French weights and recent words. `affinity.bin`, `next.tsv`: counts. No sentence ships |
| Tatoeba sentences, tatoeba.org | CC BY 2.0 FR | `data/raw/tatoeba` | French and English exports of 2026-12-19 | `affinity.bin`, `next.tsv`: counts. No sentence ships |
| French spelling dictionary "Classique" 7.7, grammalecte.net, through github.com/LibreOffice/dictionaries | MPL-2.0 | `data/raw/grammalecte` | `8a58c570f0e9cb1d908db15c878c1f371a793d8b` | Says which words heard in the transcripts are French. Not shipped |
| HeliBoard word lists, codeberg.org/eclexic/heliboard-word-list-csvs | GPL-3.0 | `data/raw/heliboard-word-list-csvs` | `76213fd8d4e6da7fec59e61b2d81574b1431ed13` | Optional benchmark. Nothing shipped comes from it |
| Lexique 3.83, lexique.org | CC BY-SA 4.0 | `data/raw/lexique` | 3.83 | French verb agreement |
| Swipe model, public, trained here on the FUTO gestures above alone | MIT data | `data/raw/runs/public` | run `futo` (8 epochs, no AZERTY), then `public` (8 epochs on `futo-5-azerty` ten times and `futo-5-en`, `--lr 0.001`), 2026-12-21 | Word reading. Generated, not committed |
| Swipe model of the owner's build | Personal traces: never published | The encrypted volume, and their own APK | run `futo`, then `final`: the same with their own gestures, 2026-12-21 | Word reading, for them alone |
| Unicode emoji-test.txt | Unicode License V3 | `data/raw/emoji` | 18.0 | Emoji catalogue |
| CLDR annotations, cldr-annotations-full | Unicode License V3 | `data/raw/emoji` | 49.0.0 | Emoji search keywords |

The assets in `android/app/src/main/assets` are generated from these sources by `tools/` and are not committed, apart from `grammar.tsv`, which is written by hand. Personal traces and learned words stay in `data/raw/personal`, which is ignored.

## Code

| Source | Licence | Files here | What was taken |
|---|---|---|---|
| ONNX, github.com/onnx/onnx | Apache-2.0 | `training/quant/proto/onnx.proto` | The model schema, unchanged, so that the quantiser can rewrite graphs |

Code from a GPL source is allowed for private use, but it forces the GPL on any later publication.

## Dependencies

Every direct dependency, and why it earns its place. `cargo machete` finds none unused. Everything else in `Cargo.lock` comes through these.

| Crate | Used by | Why |
|---|---|---|
| `hpke` | `synthboard-seal` | RFC 9180, so that sealing is not a home-made construction. It brings the RustCrypto and dalek crates |
| `sha2` | `synthboard-seal` | Key ids. Already present through `hpke` |
| `zeroize` | `synthboard-core`, `synthboard-seal`, `synthboard-ffi` | Wiping the mirrors and keys in place |
| `unicode-normalization` | `synthswipe` | Folding accents to their keys |
| `unicode-segmentation` | `synthboard-core` | One backspace removes one grapheme, emoji included |
| `chacha20poly1305`, `hkdf`, `x25519-dalek` | `synthboard-seal`, `legacy` feature only | Opening records made before HPKE, on the Mac. Not in the phone's library |
| `ort` | `synthswipe-onnx` | Runs the model, on the static ONNX Runtime 1.32.0 that `tools/build-ort.sh` builds. Chosen for speed on the A520 |
| `libfuzzer-sys` | `fuzz/` | The fuzzing harness, never shipped |
| `rayon`, `ruzstd`, `serde`, `serde_json` | `synthswipe-bench` | Mac tools only: parallel replay and reading the datasets |
| `androidx.autofill` | Android app | The style bundle password managers require for inline suggestions |
| Robolectric, Roborazzi, JUnit, AndroidX Test | Android tests | The shell's tests, never shipped |

`zeroize_derive` and `syn` run at build time only because `hpke` requires them for one derive.

### Linked into the phone's library

ONNX Runtime 1.32.0, MIT, commit `fab30a46491a40f5e4c968b80e8a59acbbb91b53`, source in `data/raw/ort/ortsrc`. `tools/build-ort.sh` merges it into `libonnxruntime.a` with what it depends on, at the versions of its `cmake/deps.txt`. MLAS is part of it. The licences below were read from each source tree.

| Component | Version | Licence | In the archive |
|---|---|---|---|
| Abseil | 20250814.0 | Apache-2.0 | Compiled |
| cpuinfo | `66ee79c0` | BSD-2-Clause | Compiled |
| FlatBuffers | 23.5.26 | Apache-2.0 | Compiled |
| ONNX | 1.23.2 | Apache-2.0 | Compiled |
| Protocol Buffers, lite runtime | 33.6 | BSD-3-Clause | Compiled |
| Eigen | `bc3b3987` | MPL-2.0, some files under others | Headers |
| date | 3.0.1 | MIT | Headers |
| GSL | 4.2.1 | MIT | Headers |
| Boost.Mp11 | 1.82.0 | BSL-1.0 | Headers |
| nlohmann/json | 3.11.3 | MIT | Headers |
| SafeInt | 3.0.28 | MIT | Headers |

### Training

`training/` is two Cargo workspaces of their own, outside the root one, so nothing here enters the keyboard's graph, `deny.toml` or `supply-chain`. Neither is shipped. Their inputs are the public datasets above, never personal traces.

| Crate | Used by | Why |
|---|---|---|
| `burn`, `burn-store` | `training/train` | Trains the model in Rust, with no Python or PyTorch, on Metal or the CPU, and writes checkpoints as safetensors |
| `burn-onnx` | `training/train` | Exports the float graph |
| `rayon` | `training/train` | Builds batches and scores checkpoints in parallel |
| `ort`, default features | `training/quant` | Calibrates, and writes `.ort`. These features download Microsoft's full prebuilt ONNX Runtime at build time, for this host tool only: the phone's minimal build can neither read `.onnx` nor write `.ort` |
| `ndarray` | `training/quant` | The tensor type `ort` takes |
| `prost`, `prost-build`, `protox` | `training/quant` | Read and write ONNX files in Rust, with no `protoc` binary |

`android/app/src/main/assets/third_party.txt` carries these components' licences and copyrights to the app, with the Rust crates, the standard library and the NDK runtime.

The NDK and the Rust compiler are pinned to their latest stable versions, in `android/gradle.properties` and `rust-toolchain.toml`.
