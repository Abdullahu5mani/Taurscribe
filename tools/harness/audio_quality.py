"""Measure decoded recordings independently of the app's diagnostics.

Dropout is measured only inside supplied speech windows. Natural pauses outside
those windows are not counted as capture failures.
"""
import math
import json
from pathlib import Path
import struct
import subprocess


def measure(samples, channels, rate, speech_windows=()):
    if not samples or channels < 1 or rate < 1 or len(samples)%channels:
        raise ValueError('Expected complete interleaved PCM frames')
    if not all(math.isfinite(x) for x in samples):
        raise ValueError('Non-finite captured audio')
    seconds=len(samples)/channels/rate
    result={'seconds':seconds,'channels':channels,'rate':rate,'channel_metrics':[]}
    for c in range(channels):
        values=samples[c::channels]
        result['channel_metrics'].append(dict(rms=math.sqrt(sum(x*x for x in values)/len(values)),
            peak=max(abs(x) for x in values), clipped_fraction=sum(abs(x)>=.999 for x in values)/len(values)))
    if channels==2:
        a,b=samples[::2],samples[1::2]
        ma,mb=sum(a)/len(a),sum(b)/len(b)
        covariance=sum((x-ma)*(y-mb) for x,y in zip(a,b))
        denominator=math.sqrt(sum((x-ma)**2 for x in a)*sum((x-mb)**2 for x in b))
        result['channel_correlation']=covariance/denominator if denominator else None
    # 10*log10(mean square), the same figure ffmpeg volumedetect calls mean_volume.
    # Silence has no finite mean; None keeps the JSON dump valid. This is not
    # the correlation: a zero-variance channel is still None there and 0.0 from
    # recording_check.channel_correlation.
    power=sum(x*x for x in samples)/len(samples)
    result['mean_db']=10*math.log10(power) if power>0 else None
    for channel,start,end in speech_windows:
        if channel not in range(channels) or not 0<=start<end<=seconds:
            raise ValueError('Speech window outside recording')
        values=samples[channel::channels]
        frames=[values[i:min(i+rate//50,int(end*rate))] for i in range(int(start*rate),int(end*rate),rate//50)]
        result['channel_metrics'][channel].setdefault('speech_windows',[]).append(dict(start=start,end=end,
            silent_frame_fraction=sum(math.sqrt(sum(x*x for x in f)/len(f))<.0001 for f in frames)/len(frames)))
    return result


def recording(path):
    """Resample for inspection only; the saved recording is never modified."""
    probe=subprocess.run(['ffprobe','-v','error','-select_streams','a:0','-show_entries','stream=channels','-of','json',str(Path(path))],
        capture_output=True,timeout=30,check=True)
    channels=int(json.loads(probe.stdout)['streams'][0]['channels'])
    result=subprocess.run(['ffmpeg','-v','error','-i',str(Path(path)),'-f','f32le','-ar','16000','pipe:1'],
        capture_output=True,timeout=120,check=True)
    if len(result.stdout)%4: raise ValueError('Truncated decoded samples')
    return measure(struct.unpack('<'+str(len(result.stdout)//4)+'f',result.stdout),channels,16000)
