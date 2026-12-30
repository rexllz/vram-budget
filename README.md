# vram-budget

A Vulkan layer for Linux that keeps games from filling an NVIDIA GPU's
memory to the last byte, so the desktop can still show their window.

On Linux the NVIDIA driver cannot always fall back to system memory for the
buffers a window is shown from. When a game has taken all the graphics
memory and you switch to another window and back, the game's picture can
freeze for good while its sound and input go on. The kernel log then says
`Failed to allocate NVKMS memory for GEM object`.

vram-budget does two things for every Vulkan program, with no list of games:

1. It tells the program a **lower memory budget** than the driver offers. A
   game that sizes its texture pools from the budget stops early by itself.
   If the game still ends up above its budget by a steady amount, the layer
   notices and lowers the budget by that amount.
2. If the next allocation would still leave too little room, it puts
   **eligible new resources in system RAM** that the GPU can reach.

It is experimental. It trades texture detail and sometimes frame time for a
picture that keeps moving. Check a game's policy on third-party layers
before using it online. See the [test results](docs/results.md) for what has
been measured and what has not.

## Is this your problem?

- A discrete NVIDIA GPU drives your monitor, in a Wayland session.
- A game's picture freezes after loading or after switching windows, with
  sound continuing.
- `journalctl -k -g 'Failed to allocate NVKMS memory'` shows entries at that
  time, and `nvidia-smi` shows almost no free memory.

A frozen picture alone has many other causes. Without the kernel message
this layer is unlikely to help.

## Install

You need x86-64 GNU/Linux, Rust 1.88 or newer with Cargo, a C linker, Bash,
GNU coreutils and jq.

```sh
git clone https://github.com/rexllz/vram-budget.git
cd vram-budget
./install.sh
```

That is all. The layer is loaded by every Vulkan program you start from now
on, including games that run through Proton. There is no daemon, kernel
module, launch wrapper or game file change, and it survives reboots.

For 32-bit games too, install your distribution's multilib C toolchain and
32-bit Vulkan loader and driver, then:

```sh
rustup target add i686-unknown-linux-gnu
./install.sh --with-32
```

The plain command updates only the 64-bit copy; use `--with-32` again to
update both. The installer builds and verifies every requested library
before it replaces anything, and running programs keep the copy they have.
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
| `VRAM_BUDGET_RESERVE_MIB=<n>` | Tell the program exactly `n` MiB less than the driver's budget. Without it the reserve starts at twice the margin described below, 1,528 MiB on a 12 GiB card, and grows by what the program is found to use beyond its budget |
| `VRAM_BUDGET_RESERVE_MIB=0` | Report the driver's budget unchanged and keep only the placement in system RAM, as before v0.3.0 |
| `DISABLE_VRAM_BUDGET=1` | Do not load the layer at all |

The variables are read when a program creates its Vulkan instance.

The layer cannot make a game fit. If the picture turns soft, the game is
trading texture detail for the lower budget: choose a texture setting that
fits the card instead of raising the budget. In the tests, the highest
texture setting at 4K on a 12 GiB card had 2.4 GB of textures demoted, and
one step lower had none.

## How it works

1. Check for a graphics instance, a discrete NVIDIA GPU driving an enabled DRM
   connector and a compatible pair of device and system memory types.
2. Report a local budget that is twice the margin below the driver's figure.
   An engine that streams textures to fit its budget then keeps that much
   free by itself, in VRAM, and the steps below become the exception. Heap
   sizes and usage stay as the driver reports them. Where a client's usage
   stays above that budget for 30 seconds, the smallest excess of that time
   is taken off the budget as well, up to a quarter of the heap.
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

[MIT](LICENSE)
