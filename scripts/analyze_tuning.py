#!/usr/bin/env python3
"""Optional diagnostic: numpy is required only for this analysis script."""
from pathlib import Path
import numpy as np


def frequency(path, low=410, high=470):
    samples = np.fromfile(path, dtype='<f4')[4000:40000]
    spectrum = np.abs(np.fft.rfft(samples * np.hanning(len(samples)), 524288))
    # The factory sound's fundamental around A4, excluding stronger harmonics.
    lo, hi = int(low * 524288 / 48000), int(high * 524288 / 48000)
    i = lo + int(np.argmax(spectrum[lo:hi]))
    a, b, c = np.log(spectrum[i - 1:i + 2])
    delta = 0.5 * (a - c) / (a - 2 * b + c)
    return (i + delta) * 48000 / 524288

root = Path(__file__).resolve().parent.parent / 'target/diagnostics'
base = frequency(root / 'tune-0.f32')
for desired in (-10, 0, 10):
    hz = frequency(root / f'tune-{desired}.f32')
    cents = 1200 * np.log2(hz / base)
    quantized = round(desired / (150 / 128)) * (150 / 128)
    print(f'{desired:+d} cent (native {quantized:+.3f}): {hz:.4f} Hz, measured {cents:+.3f} cent')
    assert abs(cents - quantized) < 0.4, 'Native detune differs by more than 0.4 cent'

if (root / 'bend.f32').exists():
    bent = frequency(root / 'bend.f32', 480, 520)
    unbent = frequency(root / 'tune-10.f32')
    bend_cents = 1200 * np.log2(bent / unbent)
    print(f'Pitch bend with detune: {bend_cents:+.3f} cent (approximately +200)')
    # Allow the hardware emulation's pitch quantization, while detecting
    # any lost pitch bend or detune being substituted for pitch bend.
    assert abs(bend_cents - 200) < 2
