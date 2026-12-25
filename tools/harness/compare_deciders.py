#!/usr/bin/env python3
"""Same seeded observations, independent assertions, honest fallback attribution.

This is fixture navigation replay; successful choices do not establish live-call
completion. No desktop actuation or speech inference runs alongside this model.
"""
import argparse
import hashlib
import json
from pathlib import Path
import random
import resource
import time
import sys
from decider_cases import cases, variants
from meeting_decider import MeetingDecider
from decider_benchmark import model_decision, evaluate


def compare(modes, model_dir, seed):
    if any(m not in ('rules','decider-strict','hybrid') for m in modes) or not modes:
        raise ValueError('Compare rules,decider-strict,hybrid')
    if len(set(modes)) != len(modes): raise ValueError('Duplicate mode')
    if any(m!='rules' for m in modes) and (not model_dir or not (model_dir/'model.safetensors').is_file()):
        raise ValueError('--model-dir must contain installed, pinned Decider weights')
    # The existing rules driver implements joining and host admission. Native
    # model-only UI goals are a different acceptance suite, not failed rules.
    rows = [row for base in cases() if base['entry'] in ('join','host') for row in variants(base,3)]
    random.Random(seed).shuffle(rows)
    digest=None
    if model_dir:
        hasher=hashlib.sha256()
        with (model_dir/'model.safetensors').open('rb') as source:
            for block in iter(lambda:source.read(1024*1024),b''): hasher.update(block)
        digest=hasher.hexdigest()
    report = {'scope':'fixture_navigation_replay_join_and_admission', 'seed':seed, 'modes':{},
              'model_sha256':digest,'rss_units':'bytes' if sys.platform=='darwin' else 'KiB'}
    for mode in modes:
        decider = MeetingDecider(backend='rules' if mode=='rules' else 'native', require_model=mode=='decider-strict',
            **({'model_name':str(model_dir)} if model_dir else {}))
        if mode!='rules' and decider.model_name!=str(model_dir):
            raise ValueError('DECIDER_MODEL must not override the requested benchmark weights')
        results=[]
        try:
            for row in rows:
                start=time.monotonic()
                try:
                    action=model_decision(decider,row)
                    results.append(dict(id=row['id'],ok=evaluate(row,action),action=action.to_dict(),seconds=time.monotonic()-start))
                except Exception as error:
                    results.append(dict(id=row['id'],ok=False,error=str(error),seconds=time.monotonic()-start))
        finally:
            decider.suspend_model()
        report['modes'][mode] = dict(results=results, completed=sum(r['ok'] for r in results), attempted=len(results),
            decision_counts=decider.decision_counts, fallback_count=len(decider.fallbacks), fallbacks=decider.fallbacks,
            seconds=sum(r['seconds'] for r in results), process_lifetime_peak_rss=resource.getrusage(resource.RUSAGE_SELF).ru_maxrss)
    return report


def successful(report):
    return all(m['completed']==m['attempted'] and (mode=='rules' or
        (m['decision_counts'].get('native',0)>0 and (mode!='decider-strict' or not m['fallback_count'])))
        for mode,m in report['modes'].items())


def main():
    p=argparse.ArgumentParser(description=__doc__)
    p.add_argument('--compare',default='rules,decider-strict,hybrid'); p.add_argument('--model-dir',type=Path)
    p.add_argument('--seed',type=int,default=42); p.add_argument('--report',type=Path,required=True)
    args=p.parse_args()
    report=compare(args.compare.split(','),args.model_dir,args.seed)
    args.report.write_text(json.dumps(report,indent=2))
    return 0 if successful(report) else 1

if __name__=='__main__': raise SystemExit(main())
