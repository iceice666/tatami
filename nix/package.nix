{
  lib,
  rustPlatform,
  git,
  makeWrapper,
  pkg-config,
  libdisplay-info_0_3,
  libgbm,
  libGL,
  libinput,
  libxkbcommon,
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
      "smithay-0.7.0" = "sha256-TV/GTfSvgfVwIFUGoASU7xm38opIBLjLMf1HeNTW07U=";
      "smithay-drm-extras-0.1.0" = "sha256-TV/GTfSvgfVwIFUGoASU7xm38opIBLjLMf1HeNTW07U=";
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
    libinput
    pam
    pipewire
    seatd
    udev
  ];
  nativeCheckInputs = [ git ];

  # The login screen shows this session.
  postInstall = ''
    install -D ${./tatami-session.sh} $out/bin/tatami-session
    install -Dm644 ${./tatami.desktop} $out/share/wayland-sessions/tatami.desktop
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
