# Security

## Report a problem

Use [GitHub's private report form](https://github.com/rexllz/vram-budget/security/advisories/new)
for issues in the current `main` branch. Include the version, the NVIDIA
driver version, the client architecture and steps to reproduce. Omit personal
paths, device identifiers and crash dumps with private data.

## What the layer can reach

- **It runs inside other programs.** The Vulkan loader adds an implicit layer
  to the Vulkan applications of your user account. The layer has the same
  permissions as each of them.
- **It changes memory decisions only.** It reports a smaller budget and can
  place eligible allocations in system RAM. It opens no network connection.
- **It installs for your user.** `install.sh` builds from the checkout and
  writes to your Vulkan layer directory. Do not run it as root.

To rule the layer out when a program misbehaves, start that program with
`DISABLE_VRAM_BUDGET=1`. To remove it, run `./install.sh --uninstall` and
restart the affected programs.

Some online games restrict third-party layers. Check the game's policy first.
