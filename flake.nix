{
  description = "Tatami, a personal desktop environment in one binary";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixpkgs-unstable";

  outputs =
    { self, nixpkgs }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAll = f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
    in
    {
      packages = forAll (pkgs: rec {
        tatami = pkgs.callPackage ./nix/package.nix { };
        default = tatami;
      });

      homeModules.default = import ./nix/home-module.nix { inherit self; };

      nixosModules.default = import ./nix/nixos-module.nix { inherit self; };

      devShells = forAll (pkgs: {
        default = pkgs.mkShell {
          inputsFrom = [ self.packages.${pkgs.stdenv.hostPlatform.system}.tatami ];
          packages = with pkgs; [
            clippy
            rust-analyzer
            rustfmt
          ];
          RUST_SRC_PATH = "${pkgs.rustPlatform.rustLibSrc}";
          inherit (self.packages.${pkgs.stdenv.hostPlatform.system}.tatami)
            TATAMI_AT_SPI
            TATAMI_DBUS_DAEMON
            ;
          LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath (
            self.packages.${pkgs.stdenv.hostPlatform.system}.tatami.guiRuntimeLibs
          );
        };
      });

      formatter = forAll (pkgs: pkgs.nixfmt);
    };
}
