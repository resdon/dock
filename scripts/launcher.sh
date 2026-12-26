#!/bin/bash
# launcher.sh - Robustly launch applications by AppId or command name with optional file arguments

APP_ID="$1"

launch_debug_enabled() {
    [ "${DOCK_LAUNCH_DEBUG:-0}" = "1" ]
}

if launch_debug_enabled; then
    debug_state_home="${XDG_STATE_HOME:-${HOME:-/tmp}/.local/state}"
    DOCK_LAUNCH_DEBUG_LOG="${DOCK_LAUNCH_DEBUG_LOG:-$debug_state_home/dock/launch.log}"
    debug_log_dir="${DOCK_LAUNCH_DEBUG_LOG%/*}"
    [ "$debug_log_dir" != "$DOCK_LAUNCH_DEBUG_LOG" ] || debug_log_dir=.
    if ! (umask 077 && mkdir -p "$debug_log_dir" && touch "$DOCK_LAUNCH_DEBUG_LOG"); then
        printf '[DOCK-LAUNCH] Cannot open debug log %s; writing diagnostics to stderr only\n' \
            "$DOCK_LAUNCH_DEBUG_LOG" >&2
        DOCK_LAUNCH_DEBUG_LOG=""
    else
        chmod 600 "$DOCK_LAUNCH_DEBUG_LOG" 2>/dev/null || true
    fi
else
    DOCK_LAUNCH_DEBUG_LOG=""
fi

launch_log() {
    local line
    line="[DOCK-LAUNCH] $(date '+%Y-%m-%dT%H:%M:%S%z') pid=$$ $*"
    printf '%s\n' "$line" >&2
    if [ -n "$DOCK_LAUNCH_DEBUG_LOG" ]; then
        printf '%s\n' "$line" >> "$DOCK_LAUNCH_DEBUG_LOG" || true
    fi
}

debug_log() {
    launch_debug_enabled || return 0
    launch_log "$@"
}

launch_log_command() {
    local command_line
    printf -v command_line '%q ' "$@"
    launch_log "command=${command_line% }"
}

debug_log_command() {
    launch_debug_enabled || return 0
    launch_log_command "$@"
}

if launch_debug_enabled; then
    debug_log "launcher started script=$0 app=$APP_ID log=${DOCK_LAUNCH_DEBUG_LOG:-stderr}"
    debug_log "session WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-unset} DISPLAY=${DISPLAY:-unset} XDG_RUNTIME_DIR=${XDG_RUNTIME_DIR:-unset} DBUS_SESSION_BUS_ADDRESS=$([ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] && printf set || printf unset)"
fi

# The dock may itself be launched with toolkit-specific scale overrides. Those
# are intended for the dock process only; leaking them into applications makes
# GTK/Qt controls and text appear magnified. Let applications use the compositor
# output scale by default. Set DOCK_PRESERVE_APP_SCALE=1 to opt out.
if [ "${DOCK_PRESERVE_APP_SCALE:-0}" != "1" ]; then
    unset GDK_SCALE GDK_DPI_SCALE GTK_SCALE GTK_DPI_SCALE \
        QT_SCALE_FACTOR QT_SCREEN_SCALE_FACTORS QT_AUTO_SCREEN_SCALE_FACTOR \
        QT_ENABLE_HIGHDPI_SCALING QT_FONT_DPI QT_DEVICE_PIXEL_RATIO \
        ELM_SCALE WINIT_X11_SCALE_FACTOR FLTK_SCALING
    # Do not let toolkit defaults reload an inherited desktop scale setting.
    # The compositor continues to scale application surfaces for the output.
    export GDK_SCALE=1 GDK_DPI_SCALE=1
    export QT_SCALE_FACTOR=1 QT_AUTO_SCREEN_SCALE_FACTOR=0
fi

if launch_debug_enabled; then
    for name in GDK_SCALE GDK_DPI_SCALE QT_SCALE_FACTOR QT_SCREEN_SCALE_FACTORS QT_FONT_DPI QT_DEVICE_PIXEL_RATIO; do
        if printenv "$name" >/dev/null 2>&1; then
            debug_log "WARNING: $name remains set to $(printenv "$name")"
        fi
    done
fi

if [ -z "$APP_ID" ]; then
    echo "Usage: $0 <app_id> [file1 file2 ...]"
    exit 1
fi

# Remove APP_ID from parameters so "$@" only contains the file paths
shift

# Helper function to execute completely detached from the current process session
run_detached() {
    launch_log "launching detached app=$APP_ID"
    launch_log_command "$@"
    if launch_debug_enabled; then
        if command -v setsid >/dev/null 2>&1; then
            debug_log "detachment=setsid"
            if [ -n "$DOCK_LAUNCH_DEBUG_LOG" ]; then
                setsid -f bash -c 'printf "[DOCK-LAUNCH] child_pid=%s\n" "$$"; exec "$@"' \
                    dock-launch-child "$@" >> "$DOCK_LAUNCH_DEBUG_LOG" \
                    2> >(tee -a "$DOCK_LAUNCH_DEBUG_LOG" >&2)
            else
                setsid -f bash -c 'printf "[DOCK-LAUNCH] child_pid=%s\n" "$$"; exec "$@"' \
                    dock-launch-child "$@"
            fi
            local result=$?
            debug_log "setsid returned status=$result app=$APP_ID"
            return "$result"
        fi

        debug_log "detachment=nohup"
        if [ -n "$DOCK_LAUNCH_DEBUG_LOG" ]; then
            nohup bash -c 'printf "[DOCK-LAUNCH] child_pid=%s\n" "$$"; exec "$@"' \
                dock-launch-child "$@" >> "$DOCK_LAUNCH_DEBUG_LOG" \
                2> >(tee -a "$DOCK_LAUNCH_DEBUG_LOG" >&2) &
        else
            nohup bash -c 'printf "[DOCK-LAUNCH] child_pid=%s\n" "$$"; exec "$@"' \
                dock-launch-child "$@" &
        fi
        local child_pid=$!
        disown "$child_pid" 2>/dev/null || true
        debug_log "background child pid=$child_pid app=$APP_ID"
        return 0
    fi

    if command -v setsid >/dev/null 2>&1; then
        setsid -f "$@" >/dev/null
    else
        nohup "$@" >/dev/null &
        disown
    fi
}

# Locate the desktop file by its desktop ID or StartupWMClass alias. For
# DBusActivatable entries, launch a sanitized copy because gtk-launch can
# delegate to the session/systemd activation environment and restore inherited
# toolkit scale overrides.
find_desktop_entry() {
    local desktop_id="$1"
    desktop_id="${desktop_id%.desktop}"
    local data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
    local data_dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
    local candidate base applications_dir

    candidate="$data_home/applications/$desktop_id.desktop"
    if [ -f "$candidate" ]; then
        printf '%s\n' "$candidate"
        return 0
    fi

    local old_ifs="$IFS"
    IFS=:
    for base in $data_dirs; do
        candidate="$base/applications/$desktop_id.desktop"
        if [ -f "$candidate" ]; then
            IFS="$old_ifs"
            printf '%s\n' "$candidate"
            return 0
        fi
    done
    IFS="$old_ifs"

    # Pins can use a window's StartupWMClass rather than the desktop-file ID.
    # Resolve that alias to the real entry ID before calling gtk-launch.
    applications_dir="$data_home/applications"
    for candidate in "$applications_dir"/*.desktop; do
        [ -f "$candidate" ] || continue
        if desktop_entry_matches_wm_class "$candidate" "$desktop_id"; then
            printf '%s\n' "$candidate"
            return 0
        fi
    done

    old_ifs="$IFS"
    IFS=:
    for base in $data_dirs; do
        applications_dir="$base/applications"
        for candidate in "$applications_dir"/*.desktop; do
            [ -f "$candidate" ] || continue
            if desktop_entry_matches_wm_class "$candidate" "$desktop_id"; then
                IFS="$old_ifs"
                printf '%s\n' "$candidate"
                return 0
            fi
        done
    done
    IFS="$old_ifs"
    return 1
}

desktop_entry_matches_wm_class() {
    awk -v wanted="$2" '
        BEGIN { in_entry=0; found=0 }
        /^\[Desktop Entry\][[:space:]]*$/ { in_entry=1; next }
        /^\[/ { in_entry=0 }
        in_entry && /^StartupWMClass[[:space:]]*=/ {
            value=$0
            sub(/^[^=]*=/, "", value)
            gsub(/^[[:space:]]+|[[:space:]]+$/, "", value)
            if (tolower(value) == tolower(wanted)) found=1
        }
        END { exit !found }
    ' "$1"
}

is_dbus_activatable_with_exec() {
    awk '
        /^\[Desktop Entry\][[:space:]]*$/ { in_entry=1; next }
        /^\[/ { if (in_entry) in_entry=0 }
        in_entry && /^DBusActivatable[[:space:]]*=[[:space:]]*true[[:space:]]*$/ { dbus=1 }
        in_entry && /^Exec[[:space:]]*=/ { exec=1 }
        END { exit !(dbus && exec) }
    ' "$1"
}

launch_dbus_entry_without_session_activation() {
    local desktop_file="$1"
    shift
    local runtime_base="${XDG_RUNTIME_DIR:-${TMPDIR:-/tmp}}"
    local temp_root temp_id temp_file data_dirs

    temp_root="$(mktemp -d "$runtime_base/dock-launch.XXXXXX")" || return 1
    mkdir -p "$temp_root/applications" || { rm -rf "$temp_root"; return 1; }
    temp_id="dock-sanitized-${APP_ID//[^A-Za-z0-9._-]/_}-$$"
    temp_file="$temp_root/applications/$temp_id.desktop"

    # Keep the original Exec/Name/Icon fields but change only DBusActivatable.
    # The temporary desktop ID ensures gtk-launch chooses this copy even when
    # the original entry lives in XDG_DATA_HOME.
    awk '
        BEGIN { in_entry=0; wrote=0 }
        /^\[Desktop Entry\][[:space:]]*$/ { in_entry=1; print; next }
        /^\[/ {
            if (in_entry && !wrote) print "DBusActivatable=false"
            in_entry=0
            print
            next
        }
        in_entry && /^DBusActivatable[[:space:]]*=/ {
            print "DBusActivatable=false"
            wrote=1
            next
        }
        { print }
        END { if (in_entry && !wrote) print "DBusActivatable=false" }
    ' "$desktop_file" > "$temp_file" || { rm -rf "$temp_root"; return 1; }

    data_dirs="${XDG_DATA_DIRS:-/usr/local/share:/usr/share}"
    debug_log "bypassing DBus activation for app=$APP_ID desktop_entry=$desktop_file"
    debug_log_command gtk-launch "$temp_id" "$@"

    # This launcher script itself is detached by the Rust dock. Run gtk-launch
    # synchronously here so the temporary desktop entry can be removed once it
    # has parsed and spawned the application's Exec command.
    if launch_debug_enabled && [ -n "$DOCK_LAUNCH_DEBUG_LOG" ]; then
        XDG_DATA_DIRS="$temp_root:$data_dirs" gtk-launch "$temp_id" "$@" \
            >> "$DOCK_LAUNCH_DEBUG_LOG" \
            2> >(tee -a "$DOCK_LAUNCH_DEBUG_LOG" >&2)
    else
        XDG_DATA_DIRS="$temp_root:$data_dirs" gtk-launch "$temp_id" "$@"
    fi
    local result=$?
    debug_log "gtk-launch returned status=$result app=$APP_ID"
    # Keep the temporary desktop file around briefly in case the application
    # reads GIO_LAUNCHED_DESKTOP_FILE after its process has started.
    ( sleep 30; rm -rf "$temp_root" ) >/dev/null 2>&1 &
    return "$result"
}

# 0. Special handler for custom local binaries like taskman
if [ "$APP_ID" = "taskman" ]; then
    if [ -x "./taskman" ]; then
        run_detached ./taskman "$@"
        exit 0
    fi
fi

# 0b. Check if this is a Steam AppID (e.g. steam_icon_730 or steam_app_730)
if [[ "$APP_ID" =~ ^steam_(icon|app)_([0-9]+)$ ]]; then
    APPID="${BASH_REMATCH[2]}"
    run_detached steam "steam://rungameid/${APPID}"
    exit 0
fi

# 1. Resolve a desktop entry and launch it by its installed desktop-file ID.
desktop_file="$(find_desktop_entry "$APP_ID" 2>/dev/null || true)"
if [ -n "$desktop_file" ]; then
    desktop_launch_id="${desktop_file##*/}"
    desktop_launch_id="${desktop_launch_id%.desktop}"
    debug_log "resolved desktop entry app=$APP_ID path=$desktop_file desktop_id=$desktop_launch_id"

    if command -v gtk-launch >/dev/null 2>&1; then
        if is_dbus_activatable_with_exec "$desktop_file"; then
            launch_dbus_entry_without_session_activation "$desktop_file" "$@"
            exit $?
        fi

        run_detached gtk-launch "$desktop_launch_id" "$@"
        exit $?
    fi

    if command -v gio >/dev/null 2>&1; then
        run_detached gio launch "$desktop_file" "$@"
        exit $?
    fi

    echo "Cannot launch $APP_ID: neither gtk-launch nor gio is available" >&2
    exit 1
fi

# 2. Try as a direct command when no desktop entry matches.
if command -v "$APP_ID" >/dev/null 2>&1; then
    debug_log "no desktop entry; resolved app command app=$APP_ID executable=$(command -v "$APP_ID")"
    run_detached "$APP_ID" "$@"
    exit $?
fi

# 3. Try stripping a reverse-DNS prefix (e.g. org.xfce.mousepad -> mousepad).
if [[ "$APP_ID" == *.* ]]; then
    SHORT_NAME="${APP_ID##*.}"
    if command -v "$SHORT_NAME" >/dev/null 2>&1; then
        debug_log "no exact command; resolved shortened app ID app=$APP_ID executable=$(command -v "$SHORT_NAME")"
        run_detached "$SHORT_NAME" "$@"
        exit $?
    fi
fi

echo "Failed to launch $APP_ID: no matching desktop entry or executable" >&2
debug_log "launch failed: no desktop entry or executable for app=$APP_ID"
exit 1
