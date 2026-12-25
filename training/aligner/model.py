"""The refiner network: log-mel window + context words -> boundary distributions.

Inputs   mel  (B, T, NMEL) float32 log-mel (common.log_mel_np), estimate at frame CENTER
         ctx  (B, CTX*CHARS) int64 character ids of words k-2, k-1 | k, k+1
Outputs  end_logp   (B, T+1) log-probabilities that word k-1 ends at frame t (index T = not in window)
         start_logp (B, T+1) same for the start of word k
         speech     (B, T)   logit that frame t is inside a word (used for the coarse stage)
"""
from __future__ import annotations

import torch
import torch.nn as nn
import torch.nn.functional as F

from common import CHARS, CTX, NMEL, T, VOCAB


class ChanNorm(nn.Module):
    """LayerNorm over channels of a (B, C, T) tensor."""

    def __init__(self, c: int):
        super().__init__()
        self.norm = nn.LayerNorm(c)

    def forward(self, x):
        return self.norm(x.transpose(1, 2)).transpose(1, 2)


class Block(nn.Module):
    def __init__(self, c: int, dilation: int, k: int = 7, expand: int = 2):
        super().__init__()
        self.dw = nn.Conv1d(c, c, k, padding=dilation * (k // 2), dilation=dilation, groups=c)
        self.norm = ChanNorm(c)
        self.pw1 = nn.Conv1d(c, c * expand, 1)
        self.pw2 = nn.Conv1d(c * expand, c, 1)

    def forward(self, x):
        return x + self.pw2(F.gelu(self.pw1(self.norm(self.dw(x)))))


class CrossAttn(nn.Module):
    def __init__(self, c: int, heads: int = 4):
        super().__init__()
        self.h = heads
        self.norm = nn.LayerNorm(c)
        self.q = nn.Linear(c, c)
        self.kv = nn.Linear(c, 2 * c)
        self.o = nn.Linear(c, c)

    def forward(self, x, mem, bias):
        # x (B, C, T); mem (B, L, C); bias (B, 1, 1, L) additive mask
        b, c, t = x.shape
        h = self.h
        q = self.q(self.norm(x.transpose(1, 2))).reshape(b, t, h, c // h).transpose(1, 2)
        k, v = self.kv(mem).chunk(2, dim=-1)
        k = k.reshape(b, -1, h, c // h).transpose(1, 2)
        v = v.reshape(b, -1, h, c // h).transpose(1, 2)
        att = torch.softmax(q @ k.transpose(-1, -2) * (c // h) ** -0.5 + bias, dim=-1)
        y = (att @ v).transpose(1, 2).reshape(b, t, c)
        return x + self.o(y).transpose(1, 2)


class Refiner(nn.Module):
    def __init__(self, c: int = 96, emb: int = 48):
        super().__init__()
        self.inp = nn.Conv1d(NMEL, c, 3, padding=1)
        self.pos = nn.Parameter(torch.zeros(1, c, T))
        self.low = nn.ModuleList([Block(c, d) for d in (1, 2, 4, 8)])
        self.speech = nn.Conv1d(c, 1, 1)
        self.char = nn.Embedding(VOCAB, emb)
        self.slot = nn.Parameter(torch.zeros(1, CTX, 1, emb))
        self.cpos = nn.Parameter(torch.zeros(1, 1, CHARS, emb))
        self.cconv = nn.Conv1d(emb, c, 3, padding=1)
        self.att1 = CrossAttn(c)
        self.mid = nn.ModuleList([Block(c, d) for d in (1, 2, 4)])
        self.att2 = CrossAttn(c)
        self.high = nn.ModuleList([Block(c, d) for d in (1, 2)])
        self.out_norm = ChanNorm(c)
        self.frame_head = nn.Conv1d(c, 2, 1)
        self.null_head = nn.Linear(2 * c, 2)
        nn.init.normal_(self.pos, std=0.02)
        nn.init.normal_(self.slot, std=0.1)
        nn.init.normal_(self.cpos, std=0.1)

    def forward(self, mel, ctx):
        # Per-window normalisation: level- and channel-invariant input.
        x = mel - mel.mean(dim=1, keepdim=True)
        x = x / (x.pow(2).mean(dim=(1, 2), keepdim=True).sqrt() + 1e-3)
        x = self.inp(x.transpose(1, 2)) + self.pos
        for blk in self.low:
            x = blk(x)
        speech = self.speech(x).squeeze(1)

        b = ctx.shape[0]
        e = self.char(ctx).reshape(b, CTX, CHARS, -1) + self.slot + self.cpos
        e = e.reshape(b, CTX * CHARS, -1)
        mem = F.gelu(self.cconv(e.transpose(1, 2))).transpose(1, 2)
        bias = (ctx == 0).to(mel.dtype).reshape(b, 1, 1, CTX * CHARS) * -1e4

        x = self.att1(x, mem, bias)
        for blk in self.mid:
            x = blk(x)
        x = self.att2(x, mem, bias)
        for blk in self.high:
            x = blk(x)
        x = self.out_norm(x)
        frame = self.frame_head(x)  # (B, 2, T)
        pooled = torch.cat([x.mean(dim=2), x.amax(dim=2)], dim=1)
        null = self.null_head(pooled).unsqueeze(2)  # (B, 2, 1)
        logits = torch.cat([frame, null], dim=2)
        logp = torch.log_softmax(logits, dim=2)
        return logp[:, 0], logp[:, 1], speech


def n_params(m: nn.Module) -> int:
    return sum(p.numel() for p in m.parameters())


if __name__ == "__main__":
    m = Refiner()
    print(n_params(m), "params")
    a, b, s = m(torch.randn(2, T, NMEL), torch.randint(0, VOCAB, (2, CTX * CHARS)))
    print(a.shape, b.shape, s.shape)
