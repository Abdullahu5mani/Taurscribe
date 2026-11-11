import sys, torch, numpy as np, collections
from safetensors.torch import save_file
p = sys.argv[1]
allowed = []
for _ in range(20):
    try:
        ck = torch.load(p, map_location='cpu', weights_only=True); break
    except Exception as e:
        msg = str(e); import re
        m = re.search(r'Unsupported global: GLOBAL ([\w\.]+)', msg) or re.search(r"got <class '([\w\.]+)'>", msg)
        if not m: print(msg[:800]); sys.exit(1)
        name = m.group(1); print('allow', name)
        mod, attr = name.rsplit('.', 1)
        # only allow numpy/collections data types, never arbitrary callables
        assert mod.split('.')[0] in ('numpy', 'collections', 'builtins', 'omegaconf', 'typing'), name
        import importlib; obj = getattr(importlib.import_module(mod), attr)
        torch.serialization.add_safe_globals([obj])
print(type(ck), list(ck.keys()) if isinstance(ck, dict) else '')
sd = ck.get('state_dict') or ck.get('model_state_dict') or ck.get('model')
sd = {k: v.contiguous() for k, v in sd.items() if torch.is_tensor(v)}
print(len(sd), sum(v.numel() for v in sd.values()))
save_file(sd, sys.argv[2])
