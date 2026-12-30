# Test results

What has been measured with the layer, on which setup, and what has not.
Start with the [installation](../README.md#install) and the
[allocation policy](policy.md).

**Status.** The original failure did not recur during the observed window
switches with v0.2.0. No controlled performance comparison has been made.

v0.3.0 also reports a lower local budget to graphics clients, see
[the budget a client is told](policy.md#the-budget-a-client-is-told). It has
two short game sessions behind it, [below](#v030-lower-reported-budget).
The larger default reserve and the learned part of later versions have no
measurements here yet.

## The failure

A game's picture stayed on a dark loading image or on its settings screen
after switching away from the game and back. Sound and input continued. In
one incident the GPU had 2 MiB free in one sample. The kernel reported
`Failed to allocate NVKMS memory for GEM object` several times within a few
seconds and Xwayland reported `Error getting buffer`. Several log entries
can describe one incident, and engine activity alone does not prove that
frames are presented.

The leading explanation is that the display path could no longer allocate a
buffer under extreme VRAM pressure. The [NVIDIA DRM allocation path](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/620.85.02/kernel-open/nvidia-drm/nvidia-drm-gem-nvkms-memory.c#L595-L612)
restricts system-memory fallback for scanout. During a workspace slide a
compositor can show parts of two workspaces and may need to composite a
scene that previously allowed direct scanout. One uncompressed 4K image at
four bytes per pixel occupies about 31.6 MiB before alignment. Actual buffer
counts and scanout transitions were not traced.

## Setup

- Linux with a Wayland compositor (niri 26.04), Xwayland, Steam and Proton.
  The game is a Direct3D 12 title running through vkd3d-proton that sizes its
  texture pools from the reported budget. The layer has no game-specific
  rules.
- A discrete NVIDIA laptop GPU with a 12,227 MiB local heap, driver
  620.85.02. One HDMI output at 3840 × 2160 and 240 Hz.
- 3840 × 2160 output with a dynamic resolution target, frame generation off,
  the highest texture and terrain settings.

## v0.2.0: placement only

| Trial | Observation | Scope |
| --- | --- | --- |
| Lowering the reported budget alone, before this layer | 2 MiB minimum sampled free VRAM and five NVKMS errors | Frozen picture with sound |
| An earlier placement build | Five switches, 647 MiB minimum sampled free, no new allocation errors | Different workload and background usage |
| Isolated nested compositor | 12 round trips with two full-screen test surfaces and an empty workspace. The returned image matched the original | 4K nested compositor at 60 Hz. No game or physical scanout |
| v0.2.0 | One round trip during loading, then 12 rapid round trips over 9 seconds | Real display and game. Workspace changes by IPC with animations, no touchpad gesture |

The rapid series alternated an occupied and an empty neighboring workspace,
with 130–680 ms away and 190–700 ms back. During that series 89 samples at
about 100 ms intervals showed 233–377 MiB physically free. Across the whole
134-second capture, including startup, the lowest observed free VRAM was
182 MiB. Global memory PSI full avg10 stayed at zero. Peaks between samples
are unknown.

The same launch then ran for 2 hours 50 minutes on a mostly static scene.
The engine's own once-a-minute reports gave a frame rate between 32 and 65
with a median of 38, a smallest budget-minus-usage of 247 MB, a peak of
1,767 MB of its data in system memory and a peak of 593 MB of demoted
textures. No NVKMS allocation failure, Xid, flip timeout or kernel OOM kill
was logged. Minute samples cannot establish frame pacing or the performance
cost of the layer.

## v0.3.0: lower reported budget

Same game and GPU. In these two sessions the desktop was drawn by a second
GPU, so the game had the card almost to itself; with the desktop on the same
card the budget is smaller. The driver's budget was about 11.0 GB and the
game was told about 9.46 GB.

| Settings | Engine's usage | Process on the card | Lowest free | Demoted textures | Frame rate |
| --- | --- | --- | --- | --- | --- |
| Highest textures, 4 minutes of play | 9.86–10.05 GB, above what it was told | up to 11,014 MiB | 614 MiB | 2.4–2.5 GB | 47–54 |
| One step lower textures and shadows, frame generation on, first minute | 8.96 GB | up to 9,778 MiB | 1,845 MiB | 0 | not settled |

No NVKMS allocation failure was logged in either session.

- The engine honored the lower budget only roughly, and the process held up
  to 1.5 GiB more than it was told. The default reserve was used up, and free
  memory fell below the margin once. A smaller reserve would not have been
  enough for this game.
- With the highest textures the lower budget showed as soft textures. The
  layer turns a freeze into lost detail; a texture setting that fits removes
  both.
- Both sessions were short, and neither included a switch to another window.

## Checks of the layer itself

- Both architectures exposed one extra memory type on the display GPU, on
  the desktop and inside the Steam runtime. The bypass and an X11 session
  exposed none. The game mapped the installed library.
- A connector that was asleep produced no extra type until the display was
  awake and a fresh client started. The instance caches that decision.
- A scope with `MemoryHigh=256M` and `MemoryMax=512M` showed about 223 MiB of
  allowance. Low-RAM and high-PSI inputs each showed zero.
- A test build simulated a low local budget and native device OOM without
  exhausting the desktop. Fill, copy and readback of 16 MiB succeeded on the
  system heap at priority 0.5 and on the local heap at 0.8. Low RAM or high
  PSI kept requests native. Native OOM with high PSI returned the failure.

## Not measured

- How much the layer places in system memory, and when. Counters for this
  should be opt-in and separate proactive placements, retries after device
  OOM, refusals due to host pressure and failed attempts.
- Frame times with and without the layer on a repeatable scene.
- Direct3D 9 to 11 titles and native Vulkan games.
- Touchpad workspace gestures, as opposed to changes by IPC.

## Where to look in the source

| Question | Relevant source |
| --- | --- |
| Was the layer discovered for the active display? | [Manifest](../vram-budget.json), [instance dispatch](../src/lib.rs), [display matching](../src/display.rs) and [loader check](../examples/check.rs) |
| Could the resource use either heap? | [Requirements translation](../src/requirements.rs) and [type masks and priorities](../src/spill.rs) |
| Did the device qualify and how much was pending? | [Device creation and allocation](../src/device.rs) |
| Which heap was tried and which errors allow a retry? | [Placement and retry logic](../src/spill.rs) |
| Was RAM fallback blocked or already charged? | [Linux memory signals](../src/pressure.rs) and [process reservations](../src/host.rs) |
| Did both architectures install correctly? | [Installer](../install.sh), [installation test](../tests/installation.rs) and [development commands](../README.md#development) |

## Collecting evidence for a report

Run these with the display awake. The two journal searches return status 1
when nothing matches.

```sh
nvidia-smi --query-gpu=name,driver_version,memory.total,memory.free --format=csv
grep -E '^(MemTotal|MemAvailable|SwapTotal|SwapFree):' /proc/meminfo
cat /proc/pressure/memory
cargo run --locked --release --example check -- --expect-active
DISABLE_VRAM_BUDGET=1 cargo run --locked --release --example check -- --expect-inactive
journalctl -b -k -g 'Failed to allocate NVKMS memory|NVRM: Xid|Flip event timeout|oom-kill|Out of memory'
journalctl --user -b -g 'Error getting buffer|Failed to (present|render|import.*buffer)'
```

Many engines write their own memory report to a log. Compare its budget and
usage lines with `nvidia-smi` at the same moment. Keep raw logs, account
details and screen captures out of reports.
