# Offline OCR

**Tools → Text from image** and the OCR capture handoff (**Capture region**, tray
**OCR region**) use an offline OCR engine when it is installed. The engine runs
PaddleOCR's PP-OCR detection and recognition models with ONNX Runtime on the CPU.
Neither the models nor the runtime ship with Kielbox, and Kielbox starts and works
without them.

When the engine is not installed, or fails to load, Windows falls back to
`Windows.Media.Ocr`, which needs an installed Windows OCR language pack. Other
platforms report "OCR engine not installed" together with the folders that were searched.
The result names the engine that produced it and the reason for any fallback.

The result lists each recognised line with its confidence and its position in the
source image (`x,y width×height`, in image pixels). Windows OCR reports no
confidence. Selectable text drawn over the image is not implemented yet.

## Install

Put these files in one folder:

| File | What |
| --- | --- |
| `det.onnx` | PP-OCR text detection model (DB) |
| `rec.onnx` | PP-OCR text recognition model (CTC) |
| `dict.txt` | The character dictionary of `rec.onnx`. Optional if the model embeds it (`character` metadata, as the RapidOCR exports below do) |
| `onnxruntime.dll` (Windows), `libonnxruntime.so` or `libonnxruntime.so.1` (Linux), `libonnxruntime.dylib` (macOS) | ONNX Runtime 1.17 or newer, CPU build. May also sit next to the Kielbox executable |

Kielbox uses the first folder that contains both models:

1. `KIELBOX_OCR_DIR`, if it is set to an absolute path;
2. `ocr\` next to `Kielbox.exe` (the executable's folder);
3. the per-user folder: `%LOCALAPPDATA%\Kielbox\ocr` on Windows,
   `~/Library/Application Support/Kielbox/ocr` on macOS and
   `$XDG_DATA_HOME/kielbox/ocr` (default `~/.local/share/kielbox/ocr`) on Linux.

The runtime library is looked up in that folder, then next to the executable. It is
always loaded by absolute path. Kielbox never loads `onnxruntime.dll` by bare name,
because Windows would then search `System32`, which can hold an older,
incompatible copy installed by Windows. `ORT_DYLIB_PATH` is not used.

Kielbox loads the engine the first time OCR runs, on the utility worker, and keeps
it loaded. A failed load is not cached. If you install the files while Kielbox is
running, the next OCR run picks them up. Restart Kielbox if the runtime library
itself failed to load.

### ONNX Runtime

Download a CPU release from <https://github.com/microsoft/onnxruntime/releases>
(for example `onnxruntime-win-x64-<version>.zip`) and copy `lib/onnxruntime.dll`
(Windows) or `lib/libonnxruntime.so.<version>` (Linux, renamed to `libonnxruntime.so`)
into the folder. GPU builds and execution providers are not used.

### Models

PaddlePaddle publishes the official PP-OCR models (Apache-2.0) in Paddle's own format,
for example <https://huggingface.co/PaddlePaddle/PP-OCRv5_mobile_det> and
`PP-OCRv5_mobile_rec`. Convert them to ONNX with
[Paddle2ONNX](https://github.com/PaddlePaddle/Paddle2ONNX). PaddlePaddle does not
publish ONNX files at a stable URL, so Kielbox has no download button.

RapidOCR publishes ready-made ONNX exports of the same models (Apache-2.0). This set
was tested end to end. Pinned to the repository revision, with SHA-256:

| Save as | Source (`https://huggingface.co/SWHL/RapidOCR/resolve/1cfba2e90fc938db55889873735088de210cc173/`) | SHA-256 |
| --- | --- | --- |
| `det.onnx` | `PP-OCRv4/ch_PP-OCRv4_det_infer.onnx` | `d2a7720d45a54257208b1e13e36a8479894cb74155a5efe29462512d42f49da9` |
| `rec.onnx` | `PP-OCRv4/ch_PP-OCRv4_rec_infer.onnx` | `48fc40f24f6d2a207a2b1091d3437eb3cc3eb6b676dc3ef9c37384005483683b` |

This recognition model embeds its dictionary. For a model that does not, use the
dictionary that was trained with it. For the Chinese/English PP-OCRv4 models that is
PaddleOCR's [`ppocr_keys_v1.txt`](https://raw.githubusercontent.com/PaddlePaddle/PaddleOCR/release/2.7/ppocr/utils/ppocr_keys_v1.txt)
(SHA-256 `28b2362ad4ab2dc38769aa72feb535e3a9ddb3fd2a7585a05920e6393b1dc7f7`), saved
as `dict.txt`. A dictionary that does not match the model is reported as a model
error rather than producing wrong text. PP-OCRv5 models use their own dictionary
(`ppocrv5_dict.txt`).

The recognition input height (48 for PP-OCRv3 and later, 32 for v2) and the class
count come from the model.

## Pipeline

Code in `crates/ocr`. Everything except `engine.rs` is plain Rust, unit tested
with synthetic tensors and without ONNX Runtime.

1. **Detection** (`det.rs`): images keep their own scale. Only images under 32 px are
   enlarged, and the long side is capped at 2400 px. Each side is rounded to a multiple
   of 32 and normalised (ImageNet mean/std, BGR). The model's probability map is
   thresholded (0.3) and split into 8-connected regions. Each region becomes a
   minimum-area rectangle that must score ≥ 0.5 mean probability. The rectangle is then
   grown by area × 1.6 / perimeter ("unclip") and scaled back to the image.
2. **Recognition** (`rec.rs`): each box is sampled straight out of the image. Boxes
   at least 1.5 times taller than wide are turned a quarter counter-clockwise. The crop
   is resized to the model height, normalised to −1…1 and zero-padded to at least 320 px.
   The output is decoded with greedy CTC: blank is class 0 and repeats collapse.
   Confidence is the mean probability of the kept characters. Lines under 0.5 are dropped.
3. **Reading order** (`order.rs`): boxes whose vertical extents overlap by half the
   shorter box share a row. Rows run top to bottom and boxes left to right. The plain
   text joins a row's boxes with a space and rows with a newline.

## Limits

- There is no angle classifier, so upside-down text is not corrected.
- Boxes are text segments. Two columns at the same height share a row.
- The Chinese/English PP-OCRv4 recogniser sometimes drops spaces between Latin
  words. In the tests below, `Hello Kielbox 12345` was read as `HelloKielbox12345`.
- Windows has not been tested yet. The library was run end to end only on Linux.

## Testing

```sh
cargo test -p ocr
# End to end with real models (ignored by default):
KIELBOX_OCR_DIR=/abs/ocr KIELBOX_OCR_TEST_IMAGE=/abs/text.png \
KIELBOX_OCR_TEST_EXPECT="quick brown fox" \
cargo test --release -p ocr --test end_to_end -- --ignored --nocapture
```

*Measured*, 2026-12-10: Linux x86_64 on an AMD Ryzen 9 5900X, release profile, ONNX
Runtime 1.20.1 CPU, the RapidOCR PP-OCRv4 models above, command as above. A
900 × 260 synthetic image with four text lines was recognised in about 100 ms, after
the models had loaded. Model loading was not timed separately.
