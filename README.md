# vram-budget

An experimental Rust Vulkan layer for NVIDIA display GPUs on Linux. It tells
graphics clients a lower memory budget than the driver offers, so a client
that sizes its pools from the budget stops before the desktop runs short.
When the next allocation would still leave little room, the layer can put
eligible new resources in GPU-accessible system RAM. It aims to keep the
desktop able to present frames when you switch windows.

A useful symptom is a frozen image with continuing audio and render activity,
together with `Failed to allocate NVKMS memory for GEM object` in the kernel log.
Check the timing against the application and compositor logs. A frozen image
alone has many possible causes.

**Scope.** Installation affects newly started Vulkan clients in the current
user's Wayland sessions, including compatible Proton titles. The layer changes
the memory types and the local budget exposed to some clients. It is
experimental and can reduce performance or texture detail. Check a game's policy on third-party layers before use. Start with
one workaround at a time.

See the [test results](docs/results.md) for what has been measured, on which
setup, and what has not.

## Try it

Use a regular desktop account on x86-64 GNU/Linux. Building needs Rust 1.88 or
newer, Cargo, a system linker, Bash, GNU coreutils and jq. The layer uses
[ash](https://github.com/ash-rs/ash) for Vulkan types. The optional check program
also needs a linkable `libvulkan.so` for each architecture you test.

```sh
git clone https://github.com/rexllz/vram-budget.git
cd vram-budget
./install.sh
```

For both x86-64 and i686, install the distribution's multilib C toolchain and
32-bit Vulkan loader and driver. With rustup, run the following from the checkout.

```sh
rustup target add i686-unknown-linux-gnu
./install.sh --with-32
```

The default command updates only the 64-bit copy. Use `--with-32` again to
update both. The installer builds and verifies the architectures of all requested
libraries before publishing any files. It replaces each library by rename, then
publishes its manifest. Running clients keep their existing mappings.

The [Vulkan loader](https://github.com/KhronosGroup/Vulkan-Loader/blob/main/docs/LoaderLayerInterface.md#linux-layer-discovery)
discovers the manifests in `$XDG_DATA_HOME/vulkan/implicit_layer.d`, normally
`~/.local/share/vulkan/implicit_layer.d`. They survive logout and reboot. Start
a fresh application with the display active. No daemon, kernel module, game
file change, launch wrapper or startup script is needed. Sandboxes need access
to the layer files and DRM sysfs entries.

### Check the installation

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

### Bypass, compare or remove

For one launch on Steam, set Launch Options to `DISABLE_VRAM_BUDGET=1 %command%`.
Remove the option to restore normal loading. A clean uninstall removes both
architectures for future processes.

`VRAM_BUDGET_RESERVE_MIB` changes how much less than the driver's budget a
client is told, in whole MiB. `0` reports the driver's budget unchanged and
leaves only the placement policy, which is the behavior before v0.3.0. Without
the variable the reserve is twice the margin below. The variable is read when
a client creates its Vulkan instance.

```sh
./install.sh --uninstall
```

## How it works

1. Check for a graphics instance, a discrete NVIDIA GPU driving an enabled DRM
   connector and a compatible pair of device and system memory types.
2. Report a local budget that is twice the margin below the driver's figure.
   An engine that streams textures to fit its budget then keeps that much
   free by itself, in VRAM, and the steps below become the exception. Heap
   sizes and usage stay as the driver reports them.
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
