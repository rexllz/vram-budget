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
and translates them back when allocating. The layer forwards heap sizes,
budget and usage values unchanged.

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
[current per-process budget and usage](https://docs.vulkan.org/refpages/latest/refpages/source/VkPhysicalDeviceMemoryBudgetPropertiesEXT.html).
A budget can change between calls. It is distinct from the physical free bytes
reported by system monitoring tools.

| Test after subtracting the incoming request | Condition to try system RAM |
| --- | --- |
| Local budget remaining | Below `min(local heap size / 16, 1 GiB)`, with a valid nonzero budget |
| System heap budget remaining | Greater than twice the margin |
| Available RAM | At least one eighth of physical RAM left, based on `MemAvailable` |

The RAM check runs only on potential diversions. It reads `/proc/meminfo` at
most four times per second per process and debits each attempted allocation
against the cached allowance. A failed read disables diversion for that sample.
Processes have separate allowances. The check cannot guarantee free RAM across
processes or capture every container memory limit.

For a 12 GiB heap, the margin is 768 MiB. Suppose a 128 MiB request arrives
with 850 MiB of local budget remaining. It would leave 722 MiB, so an eligible
allocation can go to system RAM if both system checks pass. With 960 MiB
remaining, the same request leaves 832 MiB and stays local. A high-priority
request stays on its native path in both cases.

The first allocation attempt in system RAM can fail. Only
`VK_ERROR_OUT_OF_HOST_MEMORY` and `VK_ERROR_OUT_OF_DEVICE_MEMORY` trigger
one retry using the original local type. Device loss and other errors return
directly to the client.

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
   variable removed. Verify loader discovery in both runs. Keep sampling
   interval and window switching points the same. Alternate the order for
   repeated runs.
3. Record physical free VRAM, display allocation errors and whether visible
   motion resumes when switching back. Separate kernel log entries from the
   number of visible incidents. Engine-reported FPS alone cannot confirm
   presentation. Stop a trial if the desktop becomes unresponsive.
4. Compare frame times in representative gameplay separately, with permission
   to load a save. A successful menu test alone establishes no performance claim.

## Related work

These are independent implementations. The comparison concerns their
documented mechanisms and source code. There is no head-to-head performance
benchmark.

| Project | Approach |
| --- | --- |
| [VRAM-Fallback-Layer](https://github.com/jartificer/VRAM-Fallback-Layer) | Retries failed local allocations in system memory. Its optional headroom setting can route requests earlier. It tracks compatible types from observed requirements and probes. |
| [nvram-spillover-layer](https://github.com/1LittleDrag0n/nvram-spillover-layer) | Offers explicit system-memory and driver paging modes, spill monitoring and a separate CUDA/OptiX tool. |
| [vram-budget-layer](https://github.com/nmyers217/vram-budget-layer) | Scales the visible budget and can remove some dedicated-allocation requests. |
| [DXVK configuration](https://github.com/doitsujin/dxvk/blob/master/dxvk.conf#L144-L152) | `dxgi.maxDeviceMemory` overrides the amount reported to DXGI clients. Clients can ignore the hint. |

The focus here is preserving the display path using explicit per-resource
compatibility, client-selected priority and an automatic margin on the GPU
driving the screen.
