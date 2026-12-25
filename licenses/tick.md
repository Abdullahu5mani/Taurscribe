# Tick, the word-timing model (bundled model and its training data)

`src-tauri/models/tick.onnx` is Taurscribe's own model, trained
from scratch with `training/aligner/` (no pretrained weights, no third-party code
in the app; it runs on the ONNX Runtime the app already ships).

Training and evaluation data, both licensed for commercial use with attribution:

| Data | Source | Licence |
|---|---|---|
| LibriSpeech ASR corpus (audio and transcripts): train-clean-100, train-other-500 shards 0-13 for training; dev-clean for validation; test-clean and test-other for evaluation | V. Panayotov, G. Chen, D. Povey, S. Khudanpur, "LibriSpeech: an ASR corpus based on public domain audio books", ICASSP 2015. https://www.openslr.org/12 | CC BY 4.0 |
| Word alignments of LibriSpeech made with the Montreal Forced Aligner | L. Lugosch, "LibriSpeech Alignments", Zenodo record 2619474 (2019), https://zenodo.org/records/2619474 | CC BY 4.0 |
| Both of the above, combined into Parquet files (the copy the scripts download) | `gilkeyio/librispeech-alignments` on Hugging Face | CC BY 4.0 |

The Montreal Forced Aligner itself (M. McAuliffe et al., Interspeech 2017; MIT
licence) was only used by Lugosch to make the alignments; Taurscribe does not use
or ship it.

CC BY 4.0: https://creativecommons.org/licenses/by/4.0/ . These credits satisfy
its attribution requirement for the model trained on the data. No data files are
shipped with the app.
