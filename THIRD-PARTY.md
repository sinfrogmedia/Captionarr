# What Captionarr is built with

| Part | License |
|---|---|
| Rust crates, see `Cargo.lock` | MIT, Apache-2.0, BSD, ISC, Zlib, Unicode-3.0, CC0 |
| [Tesseract](https://github.com/tesseract-ocr/tesseract) 5.5.1 and its English model (`tessdata_best`) | Apache-2.0 |
| [Leptonica](http://www.leptonica.org) 1.85.0 | BSD-2-Clause |
| [whisper.cpp](https://github.com/ggml-org/whisper.cpp) (speech-to-text) | MIT |
| WebView2Loader.dll (Microsoft Edge WebView2 SDK) | BSD-3-Clause |
| Typefaces Anybody, Atkinson Hyperlegible Next, Fira Sans | SIL Open Font License 1.1 (`ui/fonts/LICENSES.txt`) |
| `assets/words-en.txt`: the 50,000 most common words of English film subtitles, from [FrequencyWords](https://github.com/hermitdave/FrequencyWords) by Hermit Dave (OpenSubtitles 2018), counts removed | CC BY-SA 4.0 |

Downloaded by the program when it needs them, not part of it: [ffmpeg](https://ffmpeg.org) (GPL build by
[BtbN](https://github.com/BtbN/FFmpeg-Builds)), whisper.cpp for the processor, and the Whisper speech models by OpenAI (MIT).

The full license texts are in `LICENSES.txt` in the download.
