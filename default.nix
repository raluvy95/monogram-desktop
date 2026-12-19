{ pkgs, lib, stdenv, pkg-config, protobuf, libomemo-c, openssl, gtk4, libadwaita, libepoxy, libglycin-gtk4, glycin-loaders, libultrahdr, withHdr ? true, sqlite, wrapGAppsHook4, weston, dbus, makeFontsConf, adwaita-fonts, gsettings-desktop-schemas, mesa, librsvg, prosody, cacert, python3, gnome-keyring, gst_all_1, pipewire, clapper-unwrapped, bubblewrap, monogramSrc ? lib.cleanSource ./., craneLib ? import (builtins.fetchTarball {
  url = "https://github.com/ipetkov/crane/archive/79fd63528501446749c09f08cad486a58c7d173e.tar.gz";
  sha256 = "sha256-TREenflwEjxOSq292FYwbc3kEm7TDRtXCZRNWEdjBmg=";
}) { inherit pkgs; } }:
let
  src = monogramSrc;
  # GTK 4.24 replaces the first-node optimization with render-pass clip stacks.
  gtk4Fixed = if lib.versionAtLeast gtk4.version "4.24" then gtk4 else gtk4.overrideAttrs (old: {
    patches = (old.patches or []) ++ [ ./native/gtk-gpu-clip-restore.patch ];
  });
  fontConfig = makeFontsConf { fontDirectories = [ adwaita-fonts ]; };
  # HDR still decoding needs libultrahdr; pass withHdr = false on systems without it.
  hdrFeatureArgs = lib.optionalString (!withHdr) " --no-default-features";
  mathRenderer = pkgs.callPackage ./native/math { };
  commonArgs = {
    pname = "monogram-desktop";
    version = "0.2.0";
    inherit src;
    strictDeps = true;
    CARGO_BUILD_TARGET = stdenv.hostPlatform.rust.rustcTarget;
    PROTOC = "${protobuf}/bin/protoc";
    nativeBuildInputs = [ pkg-config protobuf wrapGAppsHook4 ];
    buildInputs = [ clapper-unwrapped clapper-unwrapped.lib gtk4 libadwaita libepoxy libglycin-gtk4 glycin-loaders sqlite libomemo-c openssl librsvg gsettings-desktop-schemas gst_all_1.gstreamer gst_all_1.gst-plugins-base gst_all_1.gst-plugins-good gst_all_1.gst-plugins-bad gst_all_1.gst-plugins-ugly gst_all_1.gst-libav pipewire ];
    doCheck = false;
  };
  # Only manifests/lockfiles and the real path dependency affect this source.
  dummySrc = craneLib.mkDummySrc {
    inherit src;
    extraDummyScript = ''
      rm -rf "$out/vendor/tokio-xmpp"
      cp -R ${builtins.path { path = src + "/vendor/tokio-xmpp"; name = "monogram-tokio-xmpp"; }} "$out/vendor/tokio-xmpp"
      chmod -R u+w "$out/vendor/tokio-xmpp"
    '';
  };
  cargoVendorDir = craneLib.vendorCargoDeps { inherit src; };
  cargoArtifacts = craneLib.buildDepsOnly ((builtins.removeAttrs commonArgs [ "src" ]) // {
    inherit dummySrc cargoVendorDir;
    cargoCheckExtraArgs = "--bin monogram-desktop --bin monogram-sticker-renderer --bin monogram-media-author --bin monogram-audio-preview --bin monogram-video-preview${hdrFeatureArgs}";
    cargoBuildExtraArgs = "--bin monogram-desktop --bin monogram-sticker-renderer --bin monogram-media-author --bin monogram-audio-preview --bin monogram-video-preview${hdrFeatureArgs}";
  });
in craneLib.buildPackage (commonArgs // {
  # Decoder/sink additions do not invalidate the unchanged Rust dependency build.
  buildInputs = commonArgs.buildInputs ++ lib.optional withHdr libultrahdr ++ [ gst_all_1.gst-plugins-rs ];
  MONOGRAM_MATH_HELPER = "${mathRenderer}/bin/monogram-math-renderer";
  MONOGRAM_BWRAP = "${bubblewrap}/bin/bwrap";
  inherit cargoArtifacts cargoVendorDir;
  cargoBuildExtraArgs = "--bin monogram-desktop --bin monogram-sticker-renderer --bin monogram-media-author --bin monogram-audio-preview --bin monogram-video-preview${hdrFeatureArgs}";
  passthru = { inherit cargoArtifacts gtk4Fixed mathRenderer; };
  nativeCheckInputs = [ weston dbus prosody openssl python3 gnome-keyring pkgs.kdePackages.kwin pkgs.wayland pkgs.wayland-scanner pkgs.libxkbcommon ];
  preCheck = ''
    unset DISPLAY WAYLAND_DISPLAY WAYLAND_SOCKET XAUTHORITY
    export HOME=$TMPDIR/home XDG_CACHE_HOME=$TMPDIR/cache XDG_CONFIG_HOME=$TMPDIR/config XDG_STATE_HOME=$TMPDIR/state XDG_DATA_HOME=$TMPDIR/data
    mkdir -p "$HOME" "$XDG_CACHE_HOME" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME" "$XDG_DATA_HOME"
    # Headless Wayland compositor (no X server): weston with the pixman renderer needs no GPU.
    export XDG_RUNTIME_DIR=$TMPDIR/runtime
    mkdir -m 700 "$XDG_RUNTIME_DIR"
    weston --backend=headless --renderer=pixman --socket=monogram-test --width=2000 --height=1200 >weston.log 2>&1 &
    compositor_pid=$!
    trap 'kill "$compositor_pid" 2>/dev/null || true' EXIT
    for _ in $(seq 100); do [ -S "$XDG_RUNTIME_DIR/monogram-test" ] && break; sleep 0.1; done
    test -S "$XDG_RUNTIME_DIR/monogram-test" || { cat weston.log; exit 1; }
    export LIBGL_ALWAYS_SOFTWARE=1
    export __EGL_VENDOR_LIBRARY_FILENAMES=${mesa}/share/glvnd/egl_vendor.d/50_mesa.json
    export LIBGL_DRIVERS_PATH=${mesa}/lib/dri
    export MONOGRAM_EPOXY_LIBRARY=${libepoxy}/lib/libepoxy.so.0
    export WAYLAND_DISPLAY=monogram-test GDK_BACKEND=wayland GSK_RENDERER=cairo GTK_A11Y=none G_DEBUG=fatal-criticals
    export FONTCONFIG_FILE=${fontConfig}
    export TZDIR=${pkgs.tzdata}/share/zoneinfo
    export GSETTINGS_SCHEMA_DIR=${gsettings-desktop-schemas}/share/gsettings-schemas/${gsettings-desktop-schemas.name}/glib-2.0/schemas
    export XDG_DATA_DIRS=${glycin-loaders}/share:${pkgs.shared-mime-info}/share:${gtk4}/share/gsettings-schemas/${gtk4.name}:''${XDG_DATA_DIRS:-}
  '';
  postCheck = ''
    crypto_test=
    for candidate in target/${stdenv.hostPlatform.rust.rustcTarget}/release/deps/monogram_desktop-*; do
      if [ -f "$candidate" ] && [ -x "$candidate" ] && "$candidate" --list 2>/dev/null | grep -Fx 'crypto::lifecycle::tests::isolated_identity_lifecycle: test' >/dev/null; then
        crypto_test=$candidate
        break
      fi
    done
    test -n "$crypto_test"
    HEADLESS_BACKEND=kwin HEADLESS_BUS_CONFIG=${dbus}/share/dbus-1/session.conf \
      tools/headless-gtk-test.sh --command "$crypto_test" --ignored --exact native_input::wayland_input_reaches_real_widgets --nocapture
    bash tests/keyring_fixture.sh "$crypto_test" ${dbus}/share/dbus-1/session.conf
    bash tests/keyring_fixture.sh "$crypto_test" ${dbus}/share/dbus-1/session.conf crypto::lifecycle::tests::isolated_identity_lifecycle
    bash tests/keyring_fixture.sh "$crypto_test" ${dbus}/share/dbus-1/session.conf history_window_ui::tests::live_viewport_keeps_archive_reply_and_incoming_updates
    dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- target/${stdenv.hostPlatform.rust.rustcTarget}/release/monogram-desktop --smoke-test --show-media
    transport_test=$(find target -path '*/release/deps/transport-*' -type f -executable | head -n 1)
    dbus-run-session --config-file=${dbus}/share/dbus-1/session.conf -- ${python3}/bin/python tests/xmpp_fixture.py --test-binary "$transport_test" --crypto-test-binary "$crypto_test" --bus-config ${dbus}/share/dbus-1/session.conf --app-binary target/${stdenv.hostPlatform.rust.rustcTarget}/release/monogram-desktop
    kill "$compositor_pid"
    wait "$compositor_pid" || true
    trap - EXIT
  '';
  postInstall = ''
    mkdir -p $out/share/monogram-desktop $out/share/applications $out/share/icons/hicolor/scalable/apps $out/share/doc/monogram-desktop
    cp -r assets/. $out/share/monogram-desktop/
    cp data/com.negzero.MonogramDesktop.desktop $out/share/applications/
    mkdir -p $out/share/mime/packages
    cp data/com.negzero.MonogramDesktop.xml $out/share/mime/packages/
    cp data/icons/com.negzero.MonogramDesktop.svg $out/share/icons/hicolor/scalable/apps/
    cp -r LICENSE LICENSES $out/share/doc/monogram-desktop/
    cp native/NOTICE.md $out/share/doc/monogram-desktop/native-NOTICE.md
    cp native/gtk-gpu-clip-restore.patch $out/share/doc/monogram-desktop/
    mkdir -p $out/libexec
    mv $out/bin/monogram-sticker-renderer $out/libexec/monogram-sticker-renderer
    mv $out/bin/monogram-media-author $out/libexec/monogram-media-author
    mv $out/bin/monogram-audio-preview $out/libexec/monogram-audio-preview
    mv $out/bin/monogram-video-preview $out/libexec/monogram-video-preview
    gappsWrapperArgs+=(
      --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath [ gtk4Fixed ]}
      --set MONOGRAM_MATH_HELPER ${mathRenderer}/bin/monogram-math-renderer
      --set MONOGRAM_LOTTIE_HELPER $out/libexec/monogram-sticker-renderer
      --set MONOGRAM_MEDIA_AUTHOR_HELPER $out/libexec/monogram-media-author
      --set MONOGRAM_AUDIO_PREVIEW_HELPER $out/libexec/monogram-audio-preview
      --set MONOGRAM_VIDEO_PREVIEW_HELPER $out/libexec/monogram-video-preview
      --set MONOGRAM_BWRAP ${bubblewrap}/bin/bwrap
      --prefix XDG_DATA_DIRS : $out/share
      --set MONOGRAM_ASSET_DIR $out/share/monogram-desktop
      --set MONOGRAM_EPOXY_LIBRARY ${libepoxy}/lib/libepoxy.so.0
      --set GTK_USE_PORTAL 1
      --set-default SSL_CERT_FILE ${cacert}/etc/ssl/certs/ca-bundle.crt
    )
  '';
  meta = {
    description = "Native Rust GTK/libadwaita Monogram client";
    mainProgram = "monogram-desktop";
    license = [ lib.licenses.gpl3Plus lib.licenses.gpl3Only lib.licenses.agpl3Only ];
    platforms = lib.platforms.linux;
  };
})
