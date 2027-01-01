<h1 align="center"><img src="docs/banner.svg" alt="vram-budget. Helps games leave some graphics memory for your desktop." width="100%"></h1>

<p align="center">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-0b76b8" alt="License: MIT"></a>
  <a href="#install"><img src="https://img.shields.io/badge/platform-Linux%20%C2%B7%20NVIDIA-3d6f86" alt="Platform: Linux with an NVIDIA GPU"></a>
  <a href="Cargo.toml"><img src="https://img.shields.io/badge/language-Rust-c2562d" alt="Written in Rust"></a>
  <a href="https://github.com/rexllz/vram-budget/actions/workflows/checks.yml"><img src="https://img.shields.io/github/actions/workflow/status/rexllz/vram-budget/checks.yml?branch=main&amp;label=checks" alt="Automated checks"></a>
</p>

<p align="center">
  <a href="#is-this-your-problem">Diagnosis</a> ·
  <a href="#install">Install</a> ·
  <a href="#check-that-it-is-active">Verify</a> ·
  <a href="docs/results.md">Results</a>
</p>

## What is vram-budget?

An experimental Vulkan layer for Linux desktops with an NVIDIA display GPU.
It reports a smaller memory budget to games so the desktop has room to draw
windows when you switch between them.

## Is this your problem?

- A discrete NVIDIA GPU drives your monitor, in a Wayland session.
- A game's picture freezes after loading or after switching windows, with
  sound continuing.
- `journalctl -k -g 'Failed to allocate NVKMS memory'` shows entries at that
  time, and `nvidia-smi` shows almost no free memory.

A frozen picture alone has many possible causes. Without the kernel message
this layer is unlikely to help.

Games can ignore the reported budget. Under pressure, the layer can also
place [eligible new allocations](#how-it-works) in system RAM. It cannot
move existing resources or guarantee free VRAM. You may see lower texture
detail or longer frame times. Check the game's policy on third-party
layers before using it online.

## Install

You need x86-64 GNU/Linux, Rust 1.88 or newer with Cargo, a C linker, Bash,
GNU coreutils and jq.

```sh
git clone https://github.com/rexllz/vram-budget.git
cd vram-budget
./install.sh
```

New Vulkan applications that can see your user installation pick up the
layer automatically. Running applications keep their current libraries.
[Check both the active and bypassed paths](#check-that-it-is-active).
To bypass it for one Steam launch, set `DISABLE_VRAM_BUDGET=1 %command%`
in Launch Options.

For 32-bit games too, install your distribution's multilib C toolchain and
32-bit Vulkan loader and driver, then:

```sh
rustup target add i686-unknown-linux-gnu
./install.sh --with-32
```

Use `--with-32` again to update both copies. The default install updates
only the 64-bit copy. The installer builds and verifies every requested
library before it replaces anything.

The files go to `$XDG_DATA_HOME/vulkan/implicit_layer.d`, normally
`~/.local/share/vulkan/implicit_layer.d`, where the
[Vulkan loader](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderLayerInterface.md#linux-layer-discovery)
looks for them. A sandbox needs access to those files and to the DRM entries
in sysfs.

To remove it for programs started afterwards:

```sh
./install.sh --uninstall
```

## Check that it is active

Keep a display driven by the NVIDIA GPU awake. Run these commands from the checkout.

```sh
cargo run --locked --release --example check -- --expect-active
DISABLE_VRAM_BUDGET=1 cargo run --locked --release --example check -- --expect-inactive
```

The first check expects a graphics instance to see exactly one additional
device-local choice on at least one GPU, and a local budget lower than the
driver's by the reserve. The second expects the graphics and compute layouts
and budgets to match. Both compare legacy, core and KHR memory queries and
verify heap sizes. Budgets are compared with 128 MiB of tolerance, because
other programs allocate between the two readings. The check creates no logical device and makes no GPU memory
allocations of its own. An active layout alone cannot prove that a game used it.
Live budgets can change between calls. The host allowance line estimates how
much room this process has for voluntary use of system RAM before Vulkan
budget checks. It does not describe free VRAM or reserve any memory. Run it
inside the same container or memory cgroup as the client to check its limits.

For 32-bit clients add `--target i686-unknown-linux-gnu` before `--example`.
If the active check fails, inspect the loader and the kernel's output status.

```sh
VK_LOADER_DEBUG=layer cargo run --release --locked --example check 2>&1 | grep -i vram_budget
grep -H . /sys/class/drm/card*-*/enabled
```

An attached monitor can have a disabled connector while asleep. The layer caches
the display decision per physical device for the life of the Vulkan instance.
Wake the display, then start a fresh client after a display routing change.

## Settings

None are needed. These environment variables change one launch; on Steam put
them in a game's Launch Options before `%command%`.

| Variable | Effect |
| --- | --- |
| `VRAM_BUDGET_RESERVE_MIB=<n>` | Tell the program exactly `n` MiB less than the driver's budget. Without it the reserve is four times the margin described below, 3,056 MiB on a 12 GiB card, and grows when the program still leaves too little free |
| `VRAM_BUDGET_RESERVE_MIB=0` | Report the driver's budget unchanged and keep only the placement in system RAM, as before v0.3.0 |
| `DISABLE_VRAM_BUDGET=1` | Do not load the layer at all |

The variables are read when a program creates its Vulkan instance.

The layer cannot make a game fit. If the picture turns soft, the game is
trading texture detail for the lower budget: choose a texture setting that
fits the card instead of raising the budget. In the tests, the highest
texture setting at 4K on a 12 GiB card had 2.4 GB of textures demoted, and
one step lower had none.

## How it works

![The layer reports a smaller budget to the game. Eligible new allocations can move to system RAM under pressure.](docs/budget.svg)

1. Check for a graphics instance, a discrete NVIDIA GPU driving an enabled DRM
   connector and a compatible pair of device and system memory types.
2. Report a local budget that is four times the margin below the driver's
   figure: twice to stay free, and twice because engines hold more than the
   budget they size their pools from. Heap sizes and usage stay as the
   driver reports them. Where a client still leaves less than twice the
   margin free for 30 seconds, the smallest shortfall of that time is taken
   off the budget as well, up to an eighth of the heap.
3. Offer a second way to allocate device-local memory. A resource can use this
   choice only if its Vulkan memory requirements permit both physical types.
   A strict resource in a pool rules out the flexible choice for that pool.
4. When a client selects that choice, check its enabled features, allocation
   size, priority, flags and the driver's live budgets. Include outstanding local requests
   on the same device. If the next request crosses the margin and RAM has
   room, try system memory first. Otherwise try native memory first.
5. If a qualifying native request unexpectedly runs out of device memory,
   allow one retry in system memory. Both paths check physical RAM, visible
   cgroup limits and memory stalls before using the system heap. When these
   checks block a transfer, the driver handles the original request.

The target margin is one sixteenth of the local heap, capped at 1 GiB. It
triggers a placement decision. It cannot reserve physical VRAM or move earlier
allocations. The reported budget is advice. A client can ignore it, and the
memory it gives up lowers texture detail instead of frame rate. Access over PCIe can cost frame time. Resources restricted to
VRAM, other processes and concurrent requests can still exhaust the GPU.
If both RAM and VRAM are tight, a request can fail and the process can
stall or exit. The layer does not manage the kernel's OOM policy.

See [the policy and its trade-offs](docs/policy.md) for exact checks, a worked
example, related projects and a reproducible comparison.

## Development

For a [bug report](https://github.com/rexllz/vram-budget/issues), include
the Vulkan driver version, the client architecture and the outcome of both
[activation checks](#check-that-it-is-active). Omit personal paths and device identifiers.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --release --locked
cargo test --locked --test installation -- --ignored
```

The last command installs, upgrades and removes the layer in a disposable XDG
directory. Set `TEST_MULTILIB=1` to exercise both architectures. Run
`cargo test --locked --all-targets --target i686-unknown-linux-gnu` to test the
32-bit build with a linkable 32-bit Vulkan loader.

## License

[Contributing](CONTRIBUTING.md) · [Security](SECURITY.md) · [MIT license](LICENSE)

Copyright (c) 2026 rexllz. Keep the license notice when you redistribute the code.
If you build on it, please credit it with a link:

```md
Based on [vram-budget](https://github.com/rexllz/vram-budget) by rexllz
```
