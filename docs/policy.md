# Display headroom and allocation policy

## Why the desktop needs room

A game can continue rendering while its last visible frame stays on screen.
On the NVIDIA DRM path examined here, a failed GPU allocation is retried in
system memory only for a buffer marked as unnecessary for scanout. Buffers
needed to drive the display can still fail. See the
[NVIDIA allocation path](https://github.com/NVIDIA/open-gpu-kernel-modules/blob/620.85.02/kernel-open/nvidia-drm/nvidia-drm-gem-nvkms-memory.c#L595-L612).

The workaround operates upstream, when a Vulkan client requests memory. It
leaves the kernel and compositor alone. Its effect depends on the workload
offering enough flexible allocations *before* display pressure peaks.

Workspaces are a useful stress case. During a slide, niri can include parts
of neighboring workspaces in its [visible geometry](https://github.com/YaLTeR/niri/blob/v26.04/src/layout/monitor.rs#L1505-L1514).
Its [DRM backend](https://github.com/YaLTeR/niri/blob/v26.04/src/backend/tty.rs#L1895-L1932)
can use direct scanout when the scene permits it. Compositing a more complex
scene can require other buffers. One uncompressed 3840 × 2160 image at four
bytes per pixel is about 31.6 MiB before alignment. The number of images
needed depends on the driver and the scene. The layer leaves room indirectly
through the client's placement decisions. It does not change animations,
intercept gestures or force a scanout mode.

## What a Vulkan client sees

The manifest selects `XDG_SESSION_TYPE=wayland`. A graphics instance must
enable `VK_KHR_surface`. The layer matches the device's DRM major and minor
numbers to `/sys/dev/char`, checks for an enabled connector and caches that
decision. Compute-only instances and GPUs without an active display keep
their original layouts.

On a qualifying NVIDIA discrete GPU the layer looks for two physical types.

- A pure `DEVICE_LOCAL` type on a local heap.
- A type without property flags on a non-local heap. The GPU can access this
  system memory, while the application cannot map it directly.

If either is absent or the driver already uses all 32 type slots, the
original layout passes through. Otherwise the layer inserts a flexible
choice immediately before the original local type. It shifts later indices
and translates them back when allocating. The layer forwards heap sizes
and usage values unchanged. It lowers one figure, the local heap's budget.

## The budget a client is told

Placement acts late. By the time a request crosses the margin, a client
that fills its budget has already taken the room, and every later eligible
request goes to system RAM for as long as it stays there. Engines that
stream textures size their pools from the budget and trim them when it
drops. So the layer answers `VkPhysicalDeviceMemoryBudgetPropertiesEXT`
with less than the driver offers on the local heap.

| Reserve | Budget a graphics client sees on the local heap |
| --- | --- |
| Default | Driver's budget minus four times the margin, minus what the client was found to need beyond that |
| `VRAM_BUDGET_RESERVE_MIB=n` | Driver's budget minus `n` MiB |
| `VRAM_BUDGET_RESERVE_MIB=0` | Driver's budget, as before v0.3.0 |
| Any reserve above half of the budget | Half of the driver's budget |

With four times the margin, a client that holds twice the margin more than
its reported budget is still one full margin away from the first changed
placement. For a 12 GiB heap that holds back about 3 GiB. The value is read once, when the
client creates its instance. Text that is not a whole number is ignored.

This is advice, and it has a price. A client can ignore the budget, take
its size from the heap instead or allocate past it during loading. Then the
placement rules below still apply. A client that obeys keeps less in VRAM
than it could, which shows as lower texture detail. The layer's own
placement decisions keep reading the driver's budget through the next
layer, so the two mechanisms do not compound. Compute-only instances and
GPUs without the extra choice see the driver's budget.

One earlier trial lowered the budget without the placement path and still
ended with a frozen picture at 2 MiB free. Neither mechanism replaces the
other.

### A client that overshoots

An engine can size its pools from the budget and still sit above it, because
its own accounting misses part of what the process allocates: the translation
layer's overhead, frame generation, upscaler history.

So the default reserve is four times the margin from the first query: twice
to stay free, the target, and twice as an allowance for the overshoot. The
allowance is there from the start because an engine holds the most right
after loading.

On top of that the layer compares, on every budget query, the client's local
usage with the target.

| Step | Rule |
| --- | --- |
| Reading | `excess = usage − (driver's budget − 2 × margin)`, zero when below. A client inside the allowance reads zero |
| Settling period | 30 seconds, counted from the first reading after the last change |
| What counts | The smallest excess of the period. A peak while loading, or the moments before the engine has trimmed, do not |
| Deadband | An excess under 64 MiB changes nothing |
| Change | The reported budget drops by that excess, once per period |
| Bounds | The learned part is at most an eighth of the heap, and the client never sees less than half of the driver's budget |
| Lifetime | The learned part never shrinks while the client runs. A new process starts from the default |

A client that then trims by the same amount ends up at the target and
nothing more is added. A client that ignores the budget reaches the bounds and
stays there, which costs it nothing. Not shrinking is deliberate: a budget that
moves both ways makes a streaming engine load and drop textures in turns.

Some engines have a floor that a lower budget does not move: at a given
resolution and quality they hold the same amount whatever they are told.
The budget cannot make room for them. Lower the program's own settings.

The rule works from budget queries alone. A client that asks once at startup
is never adjusted. `VRAM_BUDGET_RESERVE_MIB` turns it off: a reserve given by
the user is applied exactly.

A Vulkan resource's [memory type mask](https://docs.vulkan.org/refpages/latest/refpages/source/VkMemoryRequirements.html)
states which types can back it. The extra bit appears only where both
original types were legal. For example, suppose an allocator wants to share
one pool between two resources.

| Resource | Local | System | Flexible |
| --- | --- | --- | --- |
| Image A allows either type | Yes | Yes | Yes |
| Buffer B requires local memory | Yes | No | No |
| Intersection for A and B | Yes | No | No |

This also works for a later resource bound to an existing pool if the
allocator checks its type mask. A client hard-coding memory indices or
ignoring a resource's requirements can break. The original native choice
remains available. Selecting that choice keeps the request on its native path.

## Which requests can change placement

A device must enable `VK_EXT_memory_budget`, `VK_EXT_memory_priority`,
`VK_EXT_pageable_device_local_memory` and the pageable feature itself.
The layer never requests those extensions on a client's behalf. The extra
type can be visible even if the subsequent device cannot use the RAM path.

The request must be at least 1 MiB and explicitly carry a
[priority](https://docs.vulkan.org/refpages/latest/refpages/source/VkMemoryPriorityAllocateInfoEXT.html)
of 0.5 or below. Vulkan normally defaults to 0.5 for missing priorities.
This policy requires an explicit value. Import and export handles, address
flags, device masks and unrecognized allocation structures take the native
path. Dedicated allocations are allowed when their other checks pass.

The layer reads the driver's
[current per-process budget and usage](https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceMemoryBudgetPropertiesEXT.html),
not the lower figure it reports to the client.
A budget can change between calls. It is distinct from the physical free bytes
reported by system monitoring tools.

| Test after subtracting the incoming request | Condition to try system RAM first |
| --- | --- |
| Local budget remaining | Below `min(local heap size / 16, 1 GiB)` after accounting for other outstanding requests, with a valid nonzero budget |
| System heap budget remaining | Greater than twice the margin |
| Physical RAM | At least one eighth of `MemTotal` left, based on `MemAvailable` |
| Each visible cgroup v2 limit | Leave at least one eighth of each finite `memory.high` and `memory.max` free, using `memory.current` at that level |
| Memory stalls | `full avg10` below 1% globally and in each visible cgroup with pressure accounting |

For local memory, the layer counts requests of at least 1 MiB on the same
logical device and heap until they return, including native-only requests.
If the driver has already included a pending request in its usage, the
estimate can temporarily count it twice. The margin can also be consumed
by another process. A logical device has no control over the whole GPU.

For a 12 GiB heap, the margin is 768 MiB. Suppose a 128 MiB request arrives
with 850 MiB of local budget remaining. It would leave 722 MiB, so an eligible
allocation can go to system RAM if the system checks pass. With 960 MiB
remaining and no other requests in flight, the same request leaves 832 MiB
and stays local. With another 96 MiB pending it would leave 736 MiB, below
the margin. High-priority requests keep their native placement in all cases.

## When RAM is scarce

The host allowance starts at [`MemAvailable`](https://docs.kernel.org/filesystems/proc.html)
minus one eighth of physical RAM. Swap capacity never increases it.
[zram](https://docs.kernel.org/admin-guide/blockdev/zram.html) stores compressed
pages in RAM. Counting its logical capacity again could overstate headroom.
For every visible level of the process's [cgroup v2 hierarchy](https://docs.kernel.org/admin-guide/cgroup-v2.html#memory),
the layer also calculates `limit − current − limit / 8`. It uses the smallest
allowance and clamps negative values to zero. A parent slice shared with
other programs can be the tightest constraint.

The [kernel's memory pressure signal](https://docs.kernel.org/accounting/psi.html)
reports how often all non-idle tasks in the measured group stall together.
At or above 1% on the short moving average, the layer pauses voluntary
transfers until a later sample is below the threshold. This is a policy
choice. A brief spike can outrun the average. Missing optional controllers
and PSI files are skipped. Invalid readings or errors accessing present
controls close the RAM path for that sample.

The layer samples on demand at most four times a second per process. It
debits each attempt immediately and carries unfinished attempts into the
next sample. It never holds the accounting lock over a driver call. Separate
processes can race and namespace boundaries can hide limits. Existing RAM
allocations stay in place. The driver and kernel can still page, reclaim
or fail allocations, and an OOM handler can still terminate a process.

On a system with a user systemd manager, compare the allowance in a private
scope with that in a normal shell. This check does not fill up RAM.

```sh
cargo build --release --locked --example check
target/release/examples/check
systemd-run --user --scope -p MemoryHigh=256M -p MemoryMax=512M \
  "$PWD/target/release/examples/check"
```

## Retry rules

When system RAM is tried first, only `VK_ERROR_OUT_OF_HOST_MEMORY` and
`VK_ERROR_OUT_OF_DEVICE_MEMORY` trigger one retry using the original local
type. If a qualifying native attempt above the margin returns
`VK_ERROR_OUT_OF_DEVICE_MEMORY`, the same system budget and host checks
allow one system attempt. A native host-memory failure, device loss or any
unrecognized error returns immediately. There are at most two attempts.

## Limits

- The layer acts at allocation time. It does not track hot resources, migrate
  previous allocations, change graphics presets, enforce caps or guarantee a
  minimum frame rate. The driver may still manage residency independently.
- The flexible type looks device-local to the application. The actual backing
  can consume the system heap, so an allocator's own per-type accounting can
  diverge from driver heap accounting. This is an experimental compatibility
  trade-off. No Vulkan conformance claim is made.
- An application that uses small requests, only native types, unsupported
  features or dedicated high-priority heaps may see little change.
  New Vulkan extensions introducing memory type indices or masks need review.
- This layer targets Vulkan. OpenGL, CUDA and other backends have their own
  allocation paths. Avoid combining memory remapping layers in one process.

## Reproduce a comparison

1. Choose a repeatable loading sequence that reaches a menu without loading a
   save. Keep the same display route, resolution, graphics preset, frame
   generation setting and background applications. Record the driver, loader
   and translation layer versions.
2. Run once with `DISABLE_VRAM_BUDGET=1`, then start a fresh process with the
   variable removed. To separate the two mechanisms, add a run with
   `VRAM_BUDGET_RESERVE_MIB=0`, which keeps placement and reports the
   driver's budget. Note the budget and usage the engine itself logs. Verify loader discovery in both runs. Keep sampling
   interval and window switching points the same. Alternate the order for
   repeated runs.
3. Alternate between the game, an occupied workspace and an empty workspace.
   Include rapid reversals while a transition is still in progress. Record
   actual workspace changes, physical free VRAM, `MemAvailable`, memory
   pressure and any display allocation errors. Check visible motion on return.
   Engine-reported FPS alone cannot confirm presentation. Stop if the desktop
   becomes unresponsive or the game leaves the intended scene.
4. Compare frame times in representative gameplay separately, with permission
   to load a save. A successful menu test alone establishes no performance claim.

## Related work

These are independent implementations. The comparison concerns their
documented mechanisms and source code. There is no head-to-head performance
benchmark.

| Project | Approach |
| --- | --- |
| [VRAM-Fallback-Layer](https://github.com/jartificer/VRAM-Fallback-Layer/blob/5e2e5edd3a479034166294d217834ba68d93e769/src/vram_fallback.cpp#L374-L418) | Combines a headroom check with a retry on device-memory exhaustion. Here the extra type makes compatibility explicit for whole pools and the retry also requires available RAM. |
| [nvram-spillover-layer](https://github.com/1LittleDrag0n/nvram-spillover-layer/blob/5a127ef7387378d07cd487c1af2d16b2b415f14c/src/spillover.c#L1296-L1322) | Checks available RAM before retrying in system memory. Here proportional reserves, cgroup limits and pressure signals also constrain that decision. |
| [vram-budget-layer](https://github.com/nmyers217/vram-budget-layer/blob/fd9113395520d379e24d25ce8d7541146170ff6d/c/vram_budget_layer.c) | Scales the visible budget and can remove some dedicated-allocation requests. Here the local budget drops by a reserve tied to the placement margin, and dedicated allocation chains pass through unchanged. |
| [DXVK configuration](https://github.com/doitsujin/dxvk/blob/master/dxvk.conf#L144-L152) | `dxgi.maxDeviceMemory` overrides the amount reported to DXGI clients. Clients can ignore the hint. |

The focus here is preserving the display path using a lower reported
budget, explicit per-resource compatibility, client-selected priority and an
automatic margin on the GPU driving the screen.
