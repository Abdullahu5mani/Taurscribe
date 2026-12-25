# duet.onnx (Duet, the overlapping-voice separator)

SEAL-small separator core (epoch-266 release checkpoint), exported to ONNX
(fp32, 2.8 MB) by `training/separation/export_seal.py` + `compact_onnx.py`.

- Model: SEAL, "Mixture-Closed Reconstruction and Refinement-Aware Routing for
  Speech Separation", S.-C. Hu, Z.-X. Lin, J.-W. Hung, H.-S. Lee,
  arXiv:2610.07047. 590,463 parameters.
- Code and weights: https://github.com/Xiang-Lin75/SEAL (commit fe8f631),
  release v0.2.0 asset `seal-small-e266.tar`
  (SHA-256 1eabd30d6983eadcb7a34ac2a04d7e9aac3f1233a06544b8420ddd1c1ad766c7).
  MIT License, Copyright (c) 2026 SEAL Authors. SEAL builds on GTCRN
  (MIT, Copyright (c) 2024 Rong Xiaobin) and TIGER (MIT, Copyright (c) 2026
  Kai Li); their notices must be kept with redistributions.
- Trained on EchoSet (16 kHz, noisy and reverberant 2-speaker mixtures).
- This file's SHA-256: cf99714236e3a5ae264408555f596fd8ca0aac9a3f46083c1b72de93e38f17f0.

Input `spec` [1, 2, 251, 257]: real and imaginary parts of the mixture's STFT
(n_fft 512, hop 256, periodic Hann, centred with reflect padding) for 64,000
samples, frame-major. Output `sources` [1, 2, 2, 251, 257]: the two sources'
STFTs (source, re/im, frame, bin).

MIT License text (SEAL; the GTCRN and TIGER notices are identical apart from
the copyright line):

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
