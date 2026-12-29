{
  lib,
  rustPlatform,
  git,
  makeWrapper,
  pkg-config,
  at-spi2-core,
  dbus,
  libdisplay-info_0_3,
  libgbm,
  libGL,
  libinput,
  libxkbcommon,
  mesa,
  pam,
  pipewire,
  seatd,
  udev,
  vulkan-loader,
  wayland,
}:

let
  # wgpu and the Wayland client open these libraries at run time.
  guiRuntimeLibs = [
    libGL
    libxkbcommon
    vulkan-loader
    wayland
  ];

  # libinput waits 100 ms before it uses a new number of fingers. A quick pinch with four fingers is
  # over before that, so the Launchpad often did not open. This version does not wait for the fourth
  # finger.
  patchedLibinput = libinput.overrideAttrs (old: {
    patches = (old.patches or [ ]) ++ [ ./libinput-four-fingers.patch ];
  });
in
rustPlatform.buildRustPackage {
  pname = "tatami";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../Cargo.lock
      ../Cargo.toml
      ../src
    ];
  };
  cargoLock = {
    lockFile = ../Cargo.lock;
    outputHashes = {
      "smithay-0.7.0" = "sha256-Zla4e688go2RUFaVIkDS6MxgQWu8wiRevg/nxpnvmTo=";
      "smithay-drm-extras-0.1.0" = "sha256-Zla4e688go2RUFaVIkDS6MxgQWu8wiRevg/nxpnvmTo=";
      "wayland-backend-0.3.17" = "sha256-ABcODxxjeEc1cl13VtxbMlwLIeM83NrCk2upot8p4Xw=";
      "wayland-sys-0.31.11" = "sha256-ABcODxxjeEc1cl13VtxbMlwLIeM83NrCk2upot8p4Xw=";
    };
  };

  nativeBuildInputs = [
    makeWrapper
    pkg-config
    # The crate `pipewire` reads the C headers.
    rustPlatform.bindgenHook
  ];
  buildInputs = guiRuntimeLibs ++ [
    libdisplay-info_0_3
    libgbm
    patchedLibinput
    pam
    pipewire
    seatd
    udev
  ];
  nativeCheckInputs = [ git ];
  # The tests of the compositor draw real pictures. There is no GPU here, so Mesa uses the processor.
  preCheck = ''
    export XDG_RUNTIME_DIR=$(mktemp -d)
    export LD_LIBRARY_PATH=${lib.makeLibraryPath guiRuntimeLibs}
    export LIBGL_ALWAYS_SOFTWARE=1
    export __EGL_VENDOR_LIBRARY_FILENAMES=${mesa}/share/glvnd/egl_vendor.d/50_mesa.json
  '';

  # The apps of an AI agent use these programs, and not the ones of the user.
  env = {
    TATAMI_AT_SPI = "${at-spi2-core}/libexec/at-spi-bus-launcher";
    TATAMI_DBUS_DAEMON = "${dbus}/bin/dbus-daemon";
  };

  # The login screen shows this session.
  postInstall = ''
    install -D ${./tatami-session.sh} $out/bin/tatami-session
    install -Dm644 ${./tatami.desktop} $out/share/wayland-sessions/tatami.desktop
    install -Dm644 ${./tatami.portal} $out/share/xdg-desktop-portal/portals/tatami.portal
    substituteInPlace $out/bin/tatami-session --replace-fail @tatami@ $out/bin/tatami
    substituteInPlace $out/share/wayland-sessions/tatami.desktop \
      --replace-fail @session@ $out/bin/tatami-session
  '';

  postFixup = ''
    wrapProgram $out/bin/tatami \
      --prefix LD_LIBRARY_PATH : ${lib.makeLibraryPath guiRuntimeLibs}
  '';

  passthru = {
    inherit guiRuntimeLibs;
    providedSessions = [ "tatami" ];
  };

  meta = {
    description = "Personal desktop environment in one binary";
    license = lib.licenses.gpl3Plus;
    mainProgram = "tatami";
    platforms = lib.platforms.linux;
  };
}
