#!/usr/bin/env python3
"""Export a checkpoint to the ONNX file the app bundles.

    python export.py runs/v1/best.pt ../../src-tauri/models/tick.onnx

Weights are stored as float16 (half the size) and cast to float32 once inside the
graph, so the app feeds and reads float32 and runs on any ONNX Runtime CPU build.
Opset 17; checked against PyTorch with onnxruntime before writing.
"""
from __future__ import annotations

import sys
import tempfile
from pathlib import Path

import numpy as np
import onnx
import torch
from onnx import TensorProto, helper, numpy_helper

from common import CHARS, CTX, NMEL, T, VOCAB
from model import Refiner


def to_fp16_storage(m: onnx.ModelProto) -> onnx.ModelProto:
    g = m.graph
    new_inits, casts = [], []
    for init in g.initializer:
        arr = numpy_helper.to_array(init)
        if arr.dtype == np.float32 and arr.size >= 16:
            half_name = init.name + "__fp16"
            new_inits.append(numpy_helper.from_array(arr.astype(np.float16), half_name))
            casts.append(helper.make_node("Cast", [half_name], [init.name], to=TensorProto.FLOAT,
                                          name=init.name + "__cast"))
        else:
            new_inits.append(init)
    del g.initializer[:]
    g.initializer.extend(new_inits)
    nodes = list(g.node)
    del g.node[:]
    g.node.extend(casts + nodes)
    return m


def main() -> None:
    ckpt, out = sys.argv[1], Path(sys.argv[2])
    ck = torch.load(ckpt, map_location="cpu")
    model = Refiner(c=ck.get("channels", 96))
    model.load_state_dict(ck["model"])
    model.eval()
    mel = torch.randn(3, T, NMEL) - 5
    ctx = torch.randint(0, VOCAB, (3, CTX * CHARS))
    tmp = Path(tempfile.mkdtemp()) / "fp32.onnx"
    kw = {"dynamo": False} if "dynamo" in torch.onnx.export.__code__.co_varnames else {}
    torch.onnx.export(model, (mel, ctx), str(tmp), input_names=["mel", "ctx"],
                      output_names=["end_logp", "start_logp", "speech"], opset_version=17,
                      dynamic_axes={"mel": {0: "batch"}, "ctx": {0: "batch"}, "end_logp": {0: "batch"},
                                    "start_logp": {0: "batch"}, "speech": {0: "batch"}}, **kw)
    m = to_fp16_storage(onnx.load(str(tmp)))
    m.producer_name = "taurscribe-tick"
    onnx.checker.check_model(m)
    out.parent.mkdir(parents=True, exist_ok=True)
    onnx.save(m, str(out))

    import onnxruntime as ort
    sess = ort.InferenceSession(str(out), providers=["CPUExecutionProvider"])
    got = sess.run(None, {"mel": mel.numpy(), "ctx": ctx.numpy()})
    with torch.no_grad():
        ref = [x.numpy() for x in model(mel, ctx)]
    diff = max(float(np.abs(a - b).max()) for a, b in zip(got, ref))
    ops = sorted({n.op_type for n in m.graph.node})
    print(f"wrote {out} ({out.stat().st_size / 1024:.0f} KiB), max |onnx - torch| = {diff:.4f}")
    print("ops:", ", ".join(ops))
    assert diff < 0.05, "fp16 storage changed the outputs too much"


if __name__ == "__main__":
    main()
