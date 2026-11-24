"""Shrink an ONNX file without changing its math: dedupe identical initializers,
short value/node names, no doc strings. Verifies outputs match."""
import sys, hashlib, onnx, numpy as np, onnxruntime as ort
from onnx import numpy_helper
src, dst = sys.argv[1], sys.argv[2]
m = onnx.load(src); g = m.graph
keep = {i.name for i in g.input} | {o.name for o in g.output}
# dedupe initializers
seen, alias = {}, {}
new_inits = []
for init in g.initializer:
    a = numpy_helper.to_array(init); key = hashlib.sha1(a.tobytes() + str(a.shape).encode() + str(a.dtype).encode()).hexdigest()
    if key in seen: alias[init.name] = seen[key]
    else: seen[key] = init.name; new_inits.append(init)
del g.initializer[:]; g.initializer.extend(new_inits)
# large uniform Constant tensors (e.g. zero buffers) -> ConstantOfShape
from onnx import helper
nodes = []
for node in g.node:
    if node.op_type == 'Constant' and len(node.attribute) == 1 and node.attribute[0].type == onnx.AttributeProto.TENSOR:
        t = numpy_helper.to_array(node.attribute[0].t)
        if t.size >= 256 and (t == t.flat[0]).all():
            shape_name = node.output[0] + '_shape'
            nodes.append(helper.make_node('Constant', [], [shape_name], value=numpy_helper.from_array(np.array(t.shape, dtype=np.int64))))
            nodes.append(helper.make_node('ConstantOfShape', [shape_name], [node.output[0]], value=numpy_helper.from_array(t.flat[:1].reshape(1).copy())))
            continue
    nodes.append(node)
del g.node[:]; g.node.extend(nodes)
# rename everything else to short ids
names = {}
def short(n):
    if n == '' or n in keep: return n
    n = alias.get(n, n)
    if n not in names: names[n] = f'v{len(names):x}'
    return names[n]
for init in g.initializer: init.name = short(init.name)
for node in g.node:
    node.name = ''; node.doc_string = ''
    node.input[:] = [short(x) for x in node.input]; node.output[:] = [short(x) for x in node.output]
del g.value_info[:]
m.doc_string = ''; g.doc_string = ''
onnx.checker.check_model(m); onnx.save(m, dst)
# A dynamic axis (dim_value 0) is checked at 251 frames (4 s).
x = np.random.randn(*[d.dim_value or 251 for d in g.input[0].type.tensor_type.shape.dim]).astype(np.float32)
a = ort.InferenceSession(src).run(None, {g.input[0].name: x})[0]; b = ort.InferenceSession(dst).run(None, {g.input[0].name: x})[0]
import os; print('max diff', np.abs(a - b).max(), os.path.getsize(src), '->', os.path.getsize(dst))
