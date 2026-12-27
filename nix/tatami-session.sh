#!/usr/bin/env bash
# Runs the compositor of Tatami as a login session. The steps are the same as in `niri-session`.

# The login shell sets the variables of the user.
if [ "${1:-}" != -l ] && [ -n "${SHELL:-}" ] && grep -qxF "$SHELL" /etc/shells; then
  exec bash -c "exec -l '$SHELL' -c '$0 -l'"
fi

# All sessions of the user have the same services.
if systemctl --user -q is-active graphical-session.target; then
  echo 'A graphical session is already running.' >&2
  exit 1
fi

systemctl --user reset-failed
systemctl --user import-environment
dbus-update-activation-environment --all

# To read the messages: journalctl -t tatami
systemd-cat --identifier=tatami @tatami@ compositor --shell

# The compositor cannot do this after a crash.
systemctl --user stop tatami-session.target
systemctl --user unset-environment \
  WAYLAND_DISPLAY DISPLAY XDG_SESSION_TYPE XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP \
  TATAMI_SOCKET TATAMI_COMPOSITOR
