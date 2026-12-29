# Changelog

## Unreleased

Nothing has been released yet. So far:

- A swipe keyboard for Android, in French and English at once, on AZERTY and QWERTY, with emoji and inline password suggestions.
- A decoder that reads gestures with geometry and a very small on-device network, then uses the sentence to rank and revise words.
- A memory of corrections, encrypted on the phone, which leaves RAM whenever the keyboard hides.
- An automatic correction that knows a missing, added, swapped or doubled letter, corrects a whole word even when it is typed in two goes, and leaves handles, paths and likely new words alone.
- Words and context from free sources only, so that a full build may be shared: Android's own lists, weighted by how people speak in openly licensed videos.
- ONNX Runtime 1.32.0, built from its public sources by `tools/build-ort.sh`.
- A swipe model that its owner can refine on their own gestures, which never leaves their encrypted volume and their own build.
- Symbol pages laid out like Gboard's, with `<` and `>`, which were missing, and variants on a long press.
- No permissions, no network code and no telemetry, checked on every release by `tools/check-release.sh`.
- A television's remote in place of fingers: a ring that the arrows move over the keys and the bar, round the ends of a row; the centre key as a finger, with accents that wait for the arrows; Back; two keys for the cursor. On a television the keyboard is a card in the middle of the screen, and `-Psynthboard.onnx=false` builds it without ONNX Runtime, which a remote has no use for.
- French and English declared to Android as the keyboard's languages, so that a device that ships Synthboard turns it on by itself.
- Settings on a television as the system's own are there: a panel at the side, rows from edge to edge with the one in hand lit, and nothing that only a finger can use.
- A public release mode without tracing, third-party notices in Settings, CI for what needs no private data, and a training pipeline for public gestures.
