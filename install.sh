#!/usr/bin/env bash
# Install as the desktop user. The Vulkan loader resolves each .so relative to its manifest.
set -euo pipefail
here="$(cd -- "$(dirname -- "$0")" && pwd)"
layers="${XDG_DATA_HOME:-$HOME/.local/share}/vulkan/implicit_layer.d"
usage='Usage: ./install.sh [--with-32 | --uninstall | --help]'
case "${1:-}" in
  --help|-h) echo "$usage"; exit 0 ;;
  ''|--with-32|--uninstall) ;;
  *) echo "$usage" >&2; exit 2 ;;
esac
if (( $# > 1 )); then echo "$usage" >&2; exit 2; fi
if [[ "$layers" != /* ]]; then echo "Use an absolute XDG data directory." >&2; exit 2; fi

# Do not take ownership of another layer, an orphaned library or a symlink.
check_pair() {
  local json="$layers/vram-budget$1.json" lib="$layers/libvram_budget$1.so"
  if [[ ! -e "$json" && ! -L "$json" && ! -e "$lib" && ! -L "$lib" ]]; then return; fi
  if [[ -f "$json" && ! -L "$json" && ! -L "$lib" && ( ! -e "$lib" || -f "$lib" ) ]] &&
    jq -e --arg name "VK_LAYER_LOCAL_vram_budget${1:+_32}" --arg path "./${lib##*/}" \
      '.layer.name == $name and .layer.library_path == $path' "$json" >/dev/null; then
    return
  fi
  echo "Unexpected files for $json. Check the existing installation." >&2
  exit 1
}

check_pair ''
if [[ -n "${1:-}" ]]; then check_pair 32; fi
if [[ "${1:-}" == --uninstall ]]; then
  for suffix in '' 32; do
    for file in "$layers/vram-budget$suffix.json" "$layers/libvram_budget$suffix.so"; do
      if [[ -f "$file" ]]; then unlink "$file"; fi
    done
  done
  echo "Removed vram-budget for new processes."
  exit 0
fi

# Use Cargo's artifact paths in workspaces and with a custom target directory.
build_library() {
  cargo build --manifest-path "$here/Cargo.toml" --locked --release --lib -p vram-budget \
    --message-format=json-render-diagnostics "$@" |
    jq -er 'select(.reason == "compiler-artifact" and .target.name == "vram_budget")
      | .filenames[] | select(endswith(".so"))'
}
# Reuse the ordinary release build. Check the artifact itself in case Cargo's
# configured default target differs from the host. Read the ELF class, byte
# order, ET_DYN and machine fields (EM_X86_64 = 0x3e, EM_386 = 0x03).
check_library() {
  local header
  header="$(od -An -v -tx1 -N20 -- "$1" | tr -d '[:space:]')"
  if [[ "$header" != 7f454c46"$2"01*0300"$3"00 ]]; then
    echo "Unexpected library architecture. Check Cargo's build target." >&2
    exit 1
  fi
}
native="$(build_library)"
check_library "$native" 02 3e
compat=''
if [[ "${1:-}" == --with-32 ]]; then
  compat="$(build_library --target i686-unknown-linux-gnu)"
  check_library "$compat" 01 03
fi

# Build both targets before touching the installed files. Rename each on the
# same filesystem so processes that already mapped a library keep their copy.
mkdir -p "$layers"
stage="$(mktemp -d "$layers/.vram-budget.XXXXXXXX")"
trap 'rm -r -- "$stage"' EXIT
install -m755 "$native" "$stage/libvram_budget.so"
install -m644 "$here/vram-budget.json" "$stage/"
if [[ -n "$compat" ]]; then
  install -m755 "$compat" "$stage/libvram_budget32.so"
  jq '.layer.library_arch = "32" | .layer.library_path = "./libvram_budget32.so" | .layer.name += "_32"' \
    "$stage/vram-budget.json" > "$stage/vram-budget32.json"
fi
for file in "$stage"/*.so "$stage"/*.json; do
  mv -T -- "$file" "$layers/${file##*/}"
done
echo "Installed vram-budget in $layers for new Wayland applications."
