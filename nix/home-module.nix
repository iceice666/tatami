{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.tatami;

  mkService = description: subcommand: {
    Unit = {
      Description = description;
      PartOf = [ "graphical-session.target" ];
      After = [ "graphical-session.target" ];
      ConditionEnvironment = [ "NIRI_SOCKET" ];
    };
    Service = {
      ExecStart = "${lib.getExe cfg.package} ${subcommand}";
      Restart = "on-failure";
      RestartSec = 1;
    };
    Install.WantedBy = [ "graphical-session.target" ];
  };
in
{
  options.programs.tatami = {
    enable = lib.mkEnableOption "Tatami";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.tatami;
      defaultText = lib.literalExpression "tatami.packages.\${system}.tatami";
      description = "The Tatami package.";
    };
  };

  config = lib.mkIf cfg.enable {
    home.packages = [ cfg.package ];

    systemd.user.services = {
      tatami-core = mkService "Tatami core" "core";
      tatami-shell = mkService "Tatami shell" "shell";
    };

    # The niri configuration must have `include "tatami.kdl"` after its own binds.
    xdg.configFile."niri/tatami.kdl".source = pkgs.runCommand "tatami.kdl" { } ''
      ${lib.getExe cfg.package} niri-config --program ${lib.getExe cfg.package} > $out
    '';

    programs.fish.interactiveShellInit = builtins.readFile ./cwd-hook.fish;
    programs.git.ignores = [ ".worktrees/" ];
  };
}
