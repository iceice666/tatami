# Tells the core when an interactive shell changes its directory.
if set -q NIRI_SOCKET; or set -q TATAMI_COMPOSITOR
    function __tatami_cwd --on-variable PWD
        # A `cd` in a command substitution is only temporary.
        status is-command-substitution; and return
        command tatami ctl cwd -- $PWD >/dev/null 2>&1 &
        disown $last_pid 2>/dev/null
    end
end
