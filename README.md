# tomoshibi

tomoshibi is a telescope autoguiding engine in Rust, ported from
[PHD2](https://github.com/OpenPHDGuiding/phd2). Guide camera frames go in,
and star measurements and mount corrections come out.

It is the guider for [PSF Capture](https://github.com/theatrus/psf-capture).
It is not PHD2, and the PHD2 developers do not support it.

The crate opens no device and reads no clock. Frames and time are inputs,
so the same code runs against a camera, a recording or a synthetic frame.

## Status

Early. tomoshibi cannot guide a telescope yet.

| Part | PHD2 source | State |
|---|---|---|
| Guide star measurement | `star.cpp` | Ported, tested on synthetic frames |
| Identity, Hysteresis, ResistSwitch, Lowpass, Lowpass2 | `guide_algorithm_*.cpp` | Ported, unit tested |
| Running statistics for the Lowpass algorithms | `guiding_stats.cpp` | Ported in part |
| Synthetic guide frames | none; original | `tomoshibi-synth` |
| Z-filter | `guide_algorithm_zfilter.cpp` | Not started |
| Automatic star choice | `star.cpp` | Not started |
| A reader for PHD2 guide logs | `guidinglog.cpp` | Not started |
| Calibration and the camera-to-mount transform | `scope.cpp`, `mount.cpp` | Not started |
| The guide loop and multi-star guiding | `guider*.cpp` | Not started |
| Backlash compensation, dither and settle | `backlash_comp.cpp`, `phdcontrol.cpp` | Not started |
| A synthetic mount | `gear_simulator.cpp` | Not started |
| Predictive PEC | `guide_algorithm_gaussian_process.cpp` | Not started |

Nothing here has been compared with PHD2's own output yet. The tests check
the port against known answers: synthetic stars at known positions, and
algorithm results worked by hand from PHD2's source.

## Crates

- **`tomoshibi`**: the engine.
- **`tomoshibi-synth`**: synthetic guide frames with known star positions,
  from a seed. It contains no PHD2 code.

## How the port is done

The port reproduces PHD2's behaviour before it improves on it. Each ported
file names the PHD2 file and commit it came from, and documents any
difference. PHD2 was read at commit 9174a18 (2026-11-16, 2.6.14dev1).

Two behaviours that look odd are PHD2's and are kept:

- With the camera's saturation level unknown, a star whose three brightest
  pixels are nearly equal is reported as saturated.
- Lowpass2 keeps its current aggressiveness when given a negative one.

## Build and test

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

## Licence

BSD 3-Clause; see `LICENSE`. The ported code remains under the copyright of
PHD2's authors, whose licence texts are in `LICENSES/PHD2.txt`. `NOTICE.md`
lists each ported file with its source and copyright holders.
