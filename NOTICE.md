# Notice

tomoshibi contains code ported to Rust from PHD2
(<https://github.com/OpenPHDGuiding/phd2>), read at commit 9174a18
(2026-11-16, version 2.6.14dev1). PHD2 is distributed under the BSD
3-Clause licence. Its licence texts are in `LICENSES/PHD2.txt`, unchanged.

Each ported file names the PHD2 file it came from and keeps that file's
copyright lines.

| tomoshibi file | PHD2 source | Copyright holders |
|---|---|---|
| `crates/tomoshibi/src/star.rs` | `src/star.cpp`, `src/star.h` | Craig Stark; Bret McKee |
| `crates/tomoshibi/src/stats.rs` | `src/guiding_stats.cpp` | Bruce Waddington |
| `crates/tomoshibi/src/algorithm/identity.rs` | `src/guide_algorithm_identity.cpp` | Bret McKee; Craig Stark |
| `crates/tomoshibi/src/algorithm/hysteresis.rs` | `src/guide_algorithm_hysteresis.cpp` | Bret McKee; Craig Stark |
| `crates/tomoshibi/src/algorithm/resist_switch.rs` | `src/guide_algorithm_resistswitch.cpp` | Bret McKee; Craig Stark |
| `crates/tomoshibi/src/algorithm/lowpass.rs` | `src/guide_algorithm_lowpass.cpp` | Bret McKee; Craig Stark |
| `crates/tomoshibi/src/algorithm/lowpass2.rs` | `src/guide_algorithm_lowpass2.cpp` | Bret McKee; Craig Stark |

PHD2's licence forbids using the names of its copyright holders or
contributors to endorse or promote a product derived from it without
written permission. tomoshibi states its origin and claims no endorsement.
It is not PHD2, and the PHD2 developers do not support it.

`crates/tomoshibi-synth` is original work and contains no PHD2 code.
