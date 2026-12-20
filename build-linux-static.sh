#!/bin/sh
# Builds a fully static Linux binary (no glibc, no libusb, no OpenSSL): runs on any x86_64 distribution.
# Needs: rust (with the musl target) and zig (pip install ziglang). Works from any build machine.
set -eu
case ${FEATURES:-} in
  '') variant=readonly; set -- ;;
  flash) variant=flash; set -- --features flash ;;
  *) echo 'FEATURES must be empty (read-only) or flash' >&2; exit 2 ;;
esac
# Keep Cargo outputs and wrappers separate even for simultaneous builds of both variants.
build="$PWD/target/static-$variant"
mkdir -p "$build"
rustup target add x86_64-unknown-linux-musl
cat > "$build/xpadzap-cc.sh" <<'EOF'
#!/bin/sh
args=""
for a in "$@"; do
  case "$a" in --target=*|-target=*) ;; *) args="$args '$(printf %s "$a" | sed "s/'/'\\\\''/g")'" ;; esac
done
eval exec python3 -m ziglang cc -target x86_64-linux-musl $args
EOF
printf '#!/bin/sh\nexec python3 -m ziglang ar "$@"\n' > "$build/xpadzap-ar.sh"
chmod +x "$build/xpadzap-cc.sh" "$build/xpadzap-ar.sh"
RUSTFLAGS="-C link-self-contained=no" \
CC_x86_64_unknown_linux_musl="$build/xpadzap-cc.sh" AR_x86_64_unknown_linux_musl="$build/xpadzap-ar.sh" \
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER="$build/xpadzap-cc.sh" \
cargo build --locked --release --target x86_64-unknown-linux-musl --target-dir "$build" --no-default-features "$@"
out="target/xpadzap-$variant"
install -m 755 "$build/x86_64-unknown-linux-musl/release/xpadzap" "$out"
ls -l "$out"
