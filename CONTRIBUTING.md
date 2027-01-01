# Contributing to vram-budget

For a bug report, include the driver version, the client architecture and the
result of both [activation checks](README.md#check-that-it-is-active). Say
whether the kernel message from [the diagnosis](README.md#is-this-your-problem)
appeared. Use [private reporting](SECURITY.md) for security issues.

## Check a change

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo build --release --locked
cargo test --locked --test installation -- --ignored
```

The last command installs, upgrades and removes the layer in a temporary
directory. The other tests need no GPU.

A change to a threshold or to the placement rules also needs a run on real
hardware. Describe the card, the game, the settings and what changed, and keep
[the policy](docs/policy.md) and [the results](docs/results.md) in step.
Decide from what the driver and the kernel report, not from game names.
