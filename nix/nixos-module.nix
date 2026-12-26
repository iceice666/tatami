{ self }:
{
  config,
  lib,
  pkgs,
  ...
}:

let
  cfg = config.programs.tatami;
in
{
  options.programs.tatami = {
    enable = lib.mkEnableOption "the session and the lock screen of Tatami";
    package = lib.mkOption {
      type = lib.types.package;
      default = self.packages.${pkgs.stdenv.hostPlatform.system}.tatami;
      defaultText = lib.literalExpression "tatami.packages.\${system}.tatami";
      description = "The Tatami package.";
    };
    login.enable = lib.mkEnableOption "the login screen of Tatami";
  };

  config = lib.mkIf cfg.enable (
    lib.mkMerge [
      {
        services.displayManager.sessionPackages = [ cfg.package ];
        # The lock screen checks the password with these rules.
        security.pam.services.limes = { };
      }
      (lib.mkIf cfg.login.enable {
        services.greetd = {
          enable = true;
          settings.default_session.command = lib.escapeShellArgs [
            (lib.getExe cfg.package)
            "login"
            "--sessions"
            "${config.services.displayManager.sessionData.desktops}/share/wayland-sessions"
          ];
        };
        # greetd stops with an error if the login screen crashes. The user must still be able to log in.
        systemd.services.greetd.serviceConfig = {
          Restart = lib.mkForce "always";
          RestartSec = 1;
        };
        systemd.tmpfiles.settings.tatami-login."/var/lib/tatami-login".d = {
          user = config.services.greetd.settings.default_session.user;
          mode = "0700";
        };
      })
    ]
  );
}
