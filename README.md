> **Fact:** `serialwrap` 是 UART / device-session raw physical evidence 的唯一 authority，負責 real-device ownership、single-writer arbitration、WAL 與 recovery semantics。

# serialwrap

> **[English](#english)** ｜ **[繁體中文](#繁體中文)**

## Demo

![serialwrap — many AI agents and a human console share one UART, arbitrated and collision-free](brag-output/brag.gif)

An AI agent drives real firmware over one serial line, two ways — raw tty vs the **serialwrap** broker:
cleaner, ~2× faster, and safe for many agents (plus a human console) at once.

一個 AI agent 隔一條序列線操作真實韌體的兩種做法——裸 tty vs **serialwrap** broker：更乾淨、約 2× 快，
還能讓多個 agent（加一個真人 console）同時共用一條 UART。

**One UART. Many masters. Zero collisions.** · [▶ full clip with sound／含聲音完整版](brag-output/brag.mp4)

## Pilot — one agent, one UART, two ways ｜ 單 agent 實測

![serialwrap vs raw-tty single-agent pilot report — details in the text below](docs/images/pilot-report.png)

An AI agent (codex · gpt-5.5, headless) times a TCP handshake on an Orange Pi 3 over one UART — once
by hand on the raw tty, once through **serialwrap**. The raw-tty arm hand-builds its own framing and
pays **~2.1× the wall-clock time** and **~2.3× the generated tokens**; the broker also serializes
concurrent agents on one wire with **zero byte collisions**. Single pilot run per arm (n=1) — a
directional data point, not a benchmark.

一個 AI agent（codex · gpt-5.5，headless）在 Orange Pi 3 上隔一條 UART 量測 TCP handshake——一次直接手動
操作 raw tty，一次透過 **serialwrap**。raw tty 那組得自己搭 framing，代價是**約 2.1× 的 wall-clock 時間**
與**約 2.3× 的 generated tokens**；broker 還能把並行 agent 在同一條線上序列化、**零 byte 碰撞**。每組僅單次
pilot（n=1）——是方向性佐證，非正式 benchmark。

---

## Install

This README is the canonical operator reference. For a managed install that
materializes profiles, the broker minicom wrapper, and daemon supervision, see
[Quick Start](#quick-start). For the full Traditional Chinese reference,
including diagrams and field validation notes, see [繁體中文](#繁體中文).

```bash
# Linux x86_64, glibc >= 2.39, /usr/bin/python3.12 (Ubuntu 24.04 or later)
git clone https://github.com/hamanpaul/serialwrap && cd serialwrap
./install.sh            # download the latest release bundle, verify SHA256SUMS, run bin/serialwrap setup
serialwrap doctor
```

## Usage

`serialwrapd` owns the real UART. Agents, CLI users, and human consoles talk to
the daemon through `serialwrap`, so command execution, raw console visibility,
WAL capture, and recovery remain coordinated.

```bash
serialwrap daemon status
serialwrap session list
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<target-by-id>
serialwrap session attach --selector COM0
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
```

## Version

The canonical project version is [`VERSION`](./VERSION). Release history lives
in [`CHANGELOG.md`](./CHANGELOG.md).

---

## English

![serialwrap overview — from raw TTY to a managed, shareable UART broker, with human-in-the-loop collaboration and full state/WAL traceability](docs/images/serialwrap-en.png)

`serialwrap` is a broker for sharing one UART between multiple AI agents and
multiple human consoles. The main runtime is `serialwrapd`; the `serialwrap` CLI
and the broker-aware minicom wrapper are thin clients. The design keeps the
target UART byte-clean while preserving single-writer arbitration, transparent
console views, command result capture, and diagnostics.

### Core Features

- The target UART receives only raw commands or raw keystrokes; no begin/end
  markers are injected into the target input stream.
- Multiple minicom consoles can attach to the same COM session and observe the
  same raw RX stream.
- Foreground commands are serialized by the arbiter so agent and human writes do
  not interleave.
- Command execution supports `line`, `background`, and `interactive` modes.
- Built-in `session self-test` and `session recover` classify missing devices,
  TTY rebinding, stale bridges, target unresponsiveness, and login states.
- Always-on `raw.wal.ndjson` plus `raw.mirror.log` and `log tail-text` provide
  auditable UART evidence.

### Prerequisites

- **Linux x86_64 with glibc >= 2.39** (Ubuntu 24.04 or later)
- **`/usr/bin/python3.12`** — `install.sh` still checks it in 0.5.0. The daemon
  that runs is now the Rust `serialwrapd`, but the bundle still ships a Python
  runtime (`py/`) tied to this interpreter. Retiring the Python daemon is
  scheduled for 1.0.0 (Stage 3); see
  [Rust refactor: baseline comparison and benefits](#rust-refactor-benefits-en)
- **curl** or **wget** — to download the release (not needed with `--bundle`)
- **PyYAML** — shipped inside the bundle; no separate install
- **jq** — required by the broker minicom route
- **minicom** — required for human console workflows on Linux/WSL

Human console must always go through the broker wrapper, `serialwrap-minicom
COMx` (materialized to `~/.local/bin` by `serialwrap setup`) — never open
`minicom -D /dev/ttyUSBx` directly, or it will fight the daemon for the tty
(two-reader). See [Human Console Coexistence](#human-console-coexistence).
`serialwrap doctor` checks that the wrapper, `jq`, and `minicom` are all on
PATH.

For serial devices on Linux, add the user to `dialout` and log in again:

```bash
sudo usermod -aG dialout "$USER"
```

On WSL, enable systemd in `/etc/wsl.conf` and run `wsl --shutdown`; otherwise
`serialwrap setup` falls back to on-demand daemon supervision.

For an existing on-demand TCP client, use `serialwrap setup --on-demand` or
`./install.sh --on-demand` to preserve its configured endpoint. Automatic
setup may select systemd and change supervision modes; see the
[scope and limitations](docs/setup-tcp-endpoint.md).

### Quick Start

```bash
# Managed install: download the release bundle, verify it against SHA256SUMS,
# then run <bundle>/bin/serialwrap setup (extra arguments go to setup)
./install.sh                     # latest release
./install.sh --version 0.4.1     # a specific release
serialwrap doctor

# Check daemon and sessions
serialwrap daemon status
serialwrap session list

# Bind and attach the first target
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<target-by-id>
serialwrap session attach --selector COM0

# Run a foreground command
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
serialwrap cmd status --cmd-id <cmd_id>
```

Configuration reads use `SERIALWRAP_CONFIG`, then `~/.config/serialwrap/config.yaml`,
then `/etc/serialwrap/config.yaml` when present. The system file is read-only;
writes go to `SERIALWRAP_CONFIG` when set, otherwise to the user config path.
New runtime directories follow the process umask; Unix sockets use mode `0660`.
Set `SERIALWRAP_SOCKET_GROUP` explicitly to assign the socket group.
`daemon restart` uses `service restart` under systemd and stops, verifies exit,
then starts the same endpoint in on-demand mode.
While the daemon holds a device, the tty can no longer be opened directly (BC-04:
POSIX takes `flock` plus `TIOCEXCL` and re-scans holders before any I/O; a
conflicting open returns `DEVICE_STILL_HELD` with `pids` and `holder_unknown`).
Use `serialwrap session console-attach` for a human console, or
`serialwrap device release` to hand the raw device to an external tool.
`device release` waits up to 3 seconds for the bridge to drain and close the
handle. On timeout it returns `error_code: DRAIN_STALLED` with
`drain_stalled: true` and `drain_timeout_epoch`, and the session stays
`RECOVERING`: do not let an external tool open the device. Poll
`serialwrap session list` until the state is `RELEASED` before handing off. A
late successful close receipt still completes the release and persists
`RELEASED`. Calling `device release` again does not speed this up, and
`DRAIN_STALLED` is not retryable (`retryable: "no"`). If the state is still
`RECOVERING` when your polling limit expires, stop polling and have an operator
check the daemon and the handle.

For noisy consoles that omit the shell prompt, `cmd submit --completion-regex`
can wait for a command-specific producer marker in `line` or `background` mode.
Use fresh, anchored markers with a numeric exit code and a separate END line;
command echo alone does not prove completion. The regex must compile, fit within
1024 UTF-8 bytes, and not match an empty string; invalid values return
`INVALID_COMPLETION_REGEX` before queueing or TX. Omitting it preserves prompt
waiting. Stdout extraction trims only a profile prompt after the completion
marker, preserving responses following an earlier prompt redraw. Completion
markers remain available for caller validation. `command.get` and WAL META record the
setting; reboot continues through its existing recovery flow. See
[command completion](docs/command-completion.md).

#### Installer details

`install.sh` lives at the repository root (clone the repository or download
that file). `install.sh [--version X.Y.Z] [--bundle <dir or .tar.gz>] [--] [setup args...]`
checks the requirements first (x86_64, glibc >= 2.39, `/usr/bin/python3.12`)
and exits 2 without changing anything when one is not met. Without `--bundle`
it downloads `serialwrap-<version>-linux-x86_64.tar.gz` and `SHA256SUMS` from
the [GitHub releases](https://github.com/hamanpaul/serialwrap/releases)
(latest release unless `--version` is given), refuses to continue on a
checksum mismatch or a missing `SHA256SUMS` row, unpacks into a temporary
directory, runs `bin/serialwrap setup`, and returns its exit code. Arguments
after `--` (and unknown options such as `--user` or `--on-demand`) are passed
to `setup` unchanged. The Python wheel is still published with each release,
but the standard install no longer uses pipx.

Offline install: copy the release tarball (verify it yourself with
`sha256sum -c --ignore-missing SHA256SUMS`; `--bundle` does not download or
check `SHA256SUMS`), then run
`./install.sh --bundle serialwrap-0.4.1-linux-x86_64.tar.gz`. `--bundle` also
accepts an unpacked bundle directory. For local development, build a bundle
from the checkout and install it; a bare `./install.sh` installs the published
release, not the checkout:

```bash
scripts/rust/mkbundle.sh --release-bundle --profile release --out /tmp/sw-bundle
./install.sh --bundle /tmp/sw-bundle
```

#### Upgrading from 0.3.x (pipx)

Before upgrading, close every interactive console attached through serialwrap;
`setup` refuses with `SESSION_BUSY` while any session is busy and reports each
session's cause and suggested action. Run the new `install.sh` directly; no pipx step is needed. You can upgrade
while the 0.3.x daemon is still running by passing the current supervision
mode explicitly (`--user`, `--system --with-sudo`, or `--on-demand`). Stopping
first with `serialwrap daemon stop` is also fine, but setup does not start a
daemon that was already stopped: start it with `serialwrap service start`
(systemd) or `serialwrap daemon start` (on-demand), then run
`serialwrap doctor`. Setup takes over the `~/.local/bin/serialwrap` and
`serialwrapd` entries and keeps `config.yaml`, profiles and `state.json`.
When an old pipx install is detected, the installer prints a hint that you may
run `pipx uninstall serialwrap`; it never removes it automatically.

On Windows, each bundle `setup` or update recalculates the order from the current
User PATH value and registry type, placing the fixed install-root `bin` first,
ahead of other directories that contain `serialwrap.exe`, while preserving the other
entries and the current registry type. When it adjusts PATH, setup reports the
change and the record at `<install-root>\user-path-original.json`; before the
first PATH adjustment, that file records the original value and registry type
and is never overwritten.
`setup --rollback` changes the installed files but leaves User PATH unchanged.
If a PATH write or environment broadcast fails, the bundle installation remains
complete and setup reports `user_path_update_failed`; rerun `serialwrap setup`.

To restore the recorded User PATH manually, run this in PowerShell, replacing
`<install-root>` with the installation root. The record preserves whether the
registry value was absent and whether it used `REG_EXPAND_SZ` or `REG_SZ`:

```powershell
$backup = Get-Content '<install-root>\user-path-original.json' -Raw | ConvertFrom-Json
$key = [Microsoft.Win32.Registry]::CurrentUser.CreateSubKey('Environment')
if ($backup.present) {
  $kind = if ($backup.expandable) { [Microsoft.Win32.RegistryValueKind]::ExpandString } else { [Microsoft.Win32.RegistryValueKind]::String }
  $key.SetValue('Path', [string]$backup.value, $kind)
} else {
  $key.DeleteValue('Path', $false)
}
$key.Close()
```

Sign out of Windows and sign in again to load the restored value in new
processes.

For chained or self-rebooting commands such as `firstboot -y && reboot` or
`sysupgrade ...`, use `cmd submit --expect-reboot` (RPC
`command.submit.expect_reboot: true`). It arms the boot quiet window immediately
and follows the reboot recovery path. Without the flag, a chained reboot remains
an ordinary command and the submit response may carry a non-fatal
`CHAINED_REBOOT_WARNING`. `--mode interactive` with the flag is rejected
(`EXPECT_REBOOT_MODE_UNSUPPORTED`), non-boolean RPC values return
`INVALID_EXPECT_REBOOT`, completion regex does not override reboot handling, and
the flag does not bypass `AUTOBOOT_QUIET`. Set `--cmd-timeout` to cover the work
before reboot. The submit response echoes `expect_reboot: true` and `command.get`
reports it. See [explicit reboot](docs/expect-reboot.md).

**Upgrading, and telling which build the daemon runs.** The bundle installer
runs `serialwrap setup`; after a manual package update, run setup again. The version string
(`0.4.1`) is the same for a release, a branch build and `main`, so
`serialwrap --version` also prints a code fingerprint, e.g.
`serialwrap 0.4.1 (code 1a2b3c4d5e6f)` (a hash of the installed `sw_core/**/*.py`).
`serialwrap daemon status` reports the fingerprint of the code the running daemon
loaded when it started (`code_fingerprint`) and where it loaded it from
(`code_path`). If the two differ, the daemon is still running pre-upgrade code, and
every other command prints a one-line warning on stderr (stdout JSON is unchanged);
`serialwrap doctor` reports it as the advisory check `daemon_code_current`.
Setup never overwrites an existing profile, so fields that a later release adds
to the shipped templates are missing from an older live `profiles/default.yaml`;
Rust 0.5.1 adds the Rust-only advisory doctor check `profile_template_fields`.
It compares the shipped `profiles/default.yaml` with the single on-disk
`PROFILE_DIR/default.yaml`, and checks only top-level key presence for templates
present in both files; values and nested fields are not compared. Empty and
`null` values count as present. Its structured status is `matched`,
`missing_fields`, `not_materialized`, `unavailable`, or `no_common_templates`;
the payload also reports `missing_fields`, `compared_templates`, and `reason`.
An unavailable comparison sets this check's `ok` to false, while the advisory
does not change the overall doctor result or exit code. This check does not
report whether a running daemon has loaded or reloaded the file. OD-33 uses a
version-controlled scenario policy selected before doctor runs and passes only
when one comparable check has the exact expected missing-field mapping;
unavailable results and every unexpected difference fail the upgrade gate.
Under migration policy `p290-template-migration-v1`, setup adds only
`timeout_recovery_keys: [CTRL_C]` to a managed `platform: prpl` template when
that key is absent, including renamed templates. Existing values (including
`null`) are preserved, and this field is inserted without rewriting other
profile bytes. User profiles and system profiles are migrated before system
assets are copied; setup reports successful insertions on stderr without
changing its JSON response. A failed file remains byte-for-byte intact, and a
later setup can continue. Downgrade retains the inserted field; older Python
releases ignore it. Other platforms and targets are not migrated.
When the systemd service is active and the fingerprints differ, `serialwrap setup`
restarts the service for you and prints a `daemon_code` field with the result.
For systemd-system, `setup` only lists `sudo systemctl restart serialwrap` in
`pending_sudo` unless `--with-sudo` is given; `--no-restart` skips the restart; a
running flash never triggers it. On-demand mode never stops the daemon on its own:
run `serialwrap daemon stop` then `serialwrap daemon start`. See
[spec §8.7](docs/serialwrap-spec.md).

For a human console, use the broker wrapper instead of raw minicom:

```bash
serialwrap-minicom COM0
```

Do **not** run `minicom -D /dev/ttyUSBx` directly — it bypasses the broker and
races the daemon for the tty (two-reader). See
[Human Console Coexistence](#human-console-coexistence) for details.

### Architecture

[Interactive architecture and command-flow diagram](docs/architecture/architecture.html) — source-pinned facts and reproduction notes in [docs/architecture](docs/architecture/README.md). Open the downloaded HTML in a browser; this is the runtime call path, not a Cortex workflow.

The broker path is:

```text
CLI / minicom wrapper
  -> serialwrapd RPC
  -> SerialwrapService
  -> CommandArbiter / SessionManager
  -> UARTBridge
  -> target UART
  -> WAL + mirror log + console fan-out
```

Key modules:

- `sw_core/service.py` wires the service, RPC dispatch, arbiter, session
  manager, device watcher, and WAL writer.
- `sw_core/arbiter.py` runs one worker queue per session and enforces a single
  UART writer.
- `sw_core/session_manager.py` owns session state, binding, alias persistence,
  console attach, interactive leases, recover, and capture.
- `sw_core/uart_io.py` owns UART RX/TX, console fan-out, human raw mode, and
  deferred human input during agent commands.
- `sw_core/wal.py` writes `raw.wal.ndjson` and `raw.mirror.log`.

### Session States

Sessions normally move from `DETACHED` to `ATTACHING`, then either `ATTACHED`
or `READY`.

- `ATTACHED` means the bridge exists and human console access is available, but
  line commands are not guaranteed to be frameable.
- `READY` means agent command submission is allowed. Command-capable profiles
  reach it after a usable prompt and `ready_probe` round-trip; passthrough
  sessions reach it after 30 seconds without RX (see below).
- `RELEASED` means the real device has been handed off to an external tool.
  It survives daemon restarts. If the record's template was renamed or removed
  meanwhile, the daemon keeps a `RELEASED` placeholder (passthrough, not
  command-capable) for that COM; `device attach` on it removes the placeholder,
  unblocks the device and lets template detection create the real session on
  the same COM (OD-63). `session bind` on the placeholder does not unblock it
  (it answers `released: true`, `recommended_action: device_attach`); if
  opening the port fails, the device is still handed to dynamic detection on
  the same COM, whose open-failure handling leaves a retryable `DETACHED` row
  when a passthrough fallback template exists. Without one, no row is left
  (`device attach` answers `SESSION_NOT_FOUND`); the COM stays reserved for
  that device until it is unplugged or the daemon restarts, after which
  hotplug or restart re-detects it and assigns the COM by the usual dynamic
  rules (the original COM is not guaranteed), the same as any new device whose
  port cannot be opened.
- `FLASHING` means the MCU flash endpoint is currently bridging an external
  flasher.

Command-capable profiles require a non-empty `ready_probe`; non-passthrough
profiles without one stay at `ATTACHED` and return `PROFILE_NOT_COMMAND_CAPABLE`
for `cmd submit`. A `platform=passthrough` profile (including `others-template`)
never logs in or probes once it is selected, even when `ready_probe` is set
(SC-35): its session stays `ATTACHED` with zero TX and moves to `READY`
automatically after 30 seconds without RX. Because such a console may never print
a shell prompt, pass `--completion-regex` to `cmd submit` for every command.
Dynamic auto-detection (which selects passthrough only when no template matches)
and re-detection on each attach of a `fallback` session still send one `\n`
probe from a separate PROBE bridge before the session exists; pin the profile or
use an explicit target (or sticky) to avoid it. While `ATTACHED`, `cmd submit`
returns `SESSION_NOT_READY` with `passthrough_ready_in_s`, and `file push` /
`file pull` on a passthrough profile always return `PROFILE_NOT_COMMAND_CAPABLE`.
A passthrough command completes on `--completion-regex` when given, else on a
usable `prompt_regex`. When no completion condition matches (none is usable, or
the given regex or prompt never matches), it returns `PROMPT_TIMEOUT`
(`recovery_action: NONE`), sends no Ctrl-C or Ctrl-D, and the session stays
`READY`; read the captured output with `command.result_tail`
(`serialwrap cmd result-tail --cmd-id`).

### Profiles and Binding

Profiles live under `profiles/*.yaml` and define platform behavior, prompt
matching, login prompts, ready probes, credentials environment variable names,
and UART settings. Targets may be explicit, or the daemon can auto-detect a
template from the current UART output.

The shipped `smart4R-profile` supports Smart 4 Typ A/B's hidden console lock.
Bind the physical UART through an explicit target or a pin: dynamic detection
skips unlock profiles. Supply `SMART4R_CONSOLE_UNLOCK` to the daemon environment
or a private `env_file`; YAML stores only `console_unlock_env` and
`console_unlock_idle_s: 5`. Attach and reboot recovery wait for five seconds of
actual RX silence before probing, skip the secret when a shell prompt is already
available, and reject a CFE prompt. In Rust 0.5.1, a missing unlock secret is
handled by passively checking the current shell prompt; if no prompt is visible,
the session stays at `CREDENTIALS_UNRESOLVED` with zero TX and sends no blank
line. If Enter is needed to show the prompt, send it from the human console and
run attach/recover again. Python 0.4.x behavior is unchanged. A standalone nonce output confirms READY;
the unlock TX is excluded from WAL. The exact command
`echo b > /proc/sysrq-trigger` also enters reboot recovery. Existing profiles
retain their boot quiet behavior. See [Smart4 console lock](docs/smart4-console-lock.md)
for deployment and timing evidence.

The shipped `brcm-template` accepts spaces or tabs before and after BDK prompts
such as ` > ` and ` # `, while retaining the line-start anchor and rejecting
repeated `#`/`>` banner decorations. Existing installations must update their
`brcm-template.prompt_regex` (check it offline with `serialwrap profile test`)
and reload the daemon; a package upgrade does not update an already loaded
session's profile.

Profile selection precedence:

```text
pin > sticky > dynamic detection > others-template fallback
```

This precedence is re-applied on **every attach**, not just when a device is
seen for the first time (#181). Two consequences: `session pin` is a real escape
hatch — pin, then `session clear` to re-attach, and the session picks the pinned
template up without restarting the daemon; and the `others-template` fallback is
treated as **provisional** — a session that landed there (typically because the
board was still spewing boot logs at attach time, so nothing was ever measured)
gets another detection attempt on its next attach. Sessions resolved from an
explicit YAML `target`, from sticky, or from a successful detection are
authoritative and are never re-resolved. Detection sends `\n`, so it is skipped
inside the boot quiet window that protects U-Boot autoboot.

Use stable `/dev/serial/by-id/` or `/dev/serial/by-path/` selectors rather than
volatile `/dev/ttyUSB*` names. If several boards use the same USB-serial chip
and therefore share the same by-id value, prefer by-path.

### Dynamic session aliases

Set a readable name for a dynamic session with
`serialwrap alias set --session-id <session_id> --alias <name>`, or bind a name
to a device with `serialwrap alias assign --by-id <by-id> --alias <name>`.
By-id aliases take precedence over session aliases, which take precedence over
the automatic `<template>+<number>` name. The selected name survives daemon
restarts and pin changes; only the effective alias, session ID, and COM select
that session. Names matching `COM[0-9]+` or `<profile>:COM[0-9]+`
(case-insensitive) are reserved selectors: `alias set` and `alias assign`
return `INVALID_ARGS`. On upgrade, existing state rows using a reserved name
are ignored and remain inactive for diagnostics. `serialwrap alias list`
reports `effective` and `conflict`. When two sessions claim the same custom
name, the first keeps it and the later session uses its automatic name. A
public `alias set` request returns `INVALID_ARGS` if any other session already
owns the requested name, including when either owner is an explicit YAML
target. Explicit YAML `targets` otherwise keep their configured aliases.

### Command Modes

`line` is for commands that return to a prompt:

```bash
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
serialwrap cmd status --cmd-id <cmd_id>
```

`background` is for commands that return a prompt early but keep producing
output later:

```bash
serialwrap cmd submit --selector COM0 --mode background --source agent:bg --cmd "wl assoc scan"
serialwrap cmd result-tail --cmd-id <cmd_id> --from-chunk 0 --limit 200
```

Agent `line` and `background` commands without `--completion-regex` anchor prompt
search after the full command echo and use one RX snapshot for completion and
stdout extraction. Existing epoch-local prompt evidence can come from a
recognizable READY output (an independent nonce line followed immediately by
the same prompt as before the probe). If that evidence is absent or rejected, or
PS1 changes it, the echo prefix is the complete cleaned literal from the echo
line's real start to the echo itself. It may extend before the command TX only
within the same epoch, while its bytes remain in the RX window and its real line
start is still provable; existing evidence is never stripped to choose a suffix.
The literal must fully match the current profile regex, contain a letter or
digit, and reappear exactly from the real start of the final line through the
snapshot tail before it atomically replaces the evidence. If mutual proof
fails, existing evidence still completes only when it exactly equals the tail;
otherwise the result is partial. A human TX signal follows the existing human
path and does not learn a cross-TX prefix; the same is true when that snapshot
still has a human job in flight or a TX submit pending observer registration.
When those in-flight signals disappear, the revision change permits another
evaluation without adding a TX gate. `Path => ` appearing only as command
output cannot learn its prompt identity. Exact prompts `router => ` and
`router=> ` remain valid from those
trusted sources. Without a trailing newline, only known complete prompt evidence
containing a letter or digit may be removed as a same-line suffix after the
command echo, so `printf abc` returns `abc` and a U+0000 byte is preserved.
Symbol-only prompts such as `=> `, `> `, and `# ` are accepted only at line
start and never become evidence. Prefix prompts remain supported, and text
before the command echo is excluded from normal stdout. With no command echo and
no human TX signal, prompt evidence is not required: the current profile regex
must fully match from the real start of the final line to the snapshot tail.
An inline `abcroot@host:/# ` is only a candidate, not a completion. A tail
candidate is a final line fully matched by the prompt regex, an exact known
prompt suffix at the snapshot tail, or a matching symbol-only short suffix.
If a candidate cannot be identified,
the original deadline returns `PROMPT_TIMEOUT`, `partial:true`,
`recovery_action=NONE` without rescue keys; a timeout with no candidate and no
human TX keeps the 9af187ca recovery behavior. If post-TX RX was necessarily
trimmed by the bounded window, completion is `ok:true, partial:true` with no
error code. Known limitations: an echo-prefix line start that was trimmed, or a
prompt not on the same line as the echo, cannot establish mutual proof and may
return partial; consecutive prompts on one line are also not learned from a
suffix.
Compatibility limitation: if the first line after the echo exactly equals the
command and more output follows, that line is treated as a repeated echo and
removed. Use `completion_regex` or a marker when that output must be preserved.

The capture stays active while the command is running, even after a quiet
window. Once the command is terminal, the actor closes it after
`quiet_window_s` has elapsed since the later of command completion and the
most recent RX. `command.result_tail` is read-only, so polling does not change
that timing. Starting another foreground or interactive command, or detaching
the session, still closes it immediately.

`interactive` is for full-screen or key-driven workflows:

```bash
serialwrap session interactive-open --selector COM0 --owner agent:menu --command "menuconfig"
serialwrap session interactive-send --interactive-id <interactive_id> --data down --encoding key
serialwrap session interactive-close --interactive-id <interactive_id>
```

Supported key encodings include `enter`, `tab`, `escape`, `ctrl-c`, `ctrl-d`,
`up`, `down`, `left`, and `right`.

#### Source labels (`--source`)

`--source` (`cmd submit`, `file push`, `file pull`, `device release`) is not just
a tracking label: the daemon uses the raw RPC value to decide command timeout
behavior. `interactive-open --owner` identifies the lease owner; it does not grant
human command authority.

| Prefix | Class | On command timeout (no prompt came back) |
|--------|-------|------------------------------------------|
| `agent:<name>`, or any other string (`agent`, `codex`, ...) | agent | Uses the profile's `timeout_recovery_keys` in order (default `[CTRL_C]`); no keys inside the boot quiet window |
| Bare RPC source `human` / `human:` | Normalized to `human:cli`; human per OD-74 | Sends **no keys**; command timeout promotes to an interactive lease; passes the human gate |
| Explicit `human:<name>` (including `human:cli`) | Display class is human; agent per DF-02 | Agent timeout and boot quiet behavior; `source_class` does not grant permission |
| `system`, `system:*` | reserved | Internal only (forced recovery, self-test, login probes); external callers get `SOURCE_RESERVED` |

The recovery keys come from `timeout_recovery_keys` in the target or template.
An omitted or `null` template value defaults to `[CTRL_C]`; an omitted or `null`
target value inherits the template. An explicit list replaces the inherited
list, and `[]` sends no recovery keys. The shipped `prpl-template` explicitly
sets `[CTRL_C]`: Ctrl-D on a logged-in ash prompt is EOF and logs the console
out. If no configured key restores the prompt, the command returns
`PROMPT_TIMEOUT` and the session moves to `ATTACHED`. Any general recovery
invalidates deferred human input, including when the list is empty. The same
list is used by `session recover` on a `READY` session. Unknown names,
duplicates or a non-list value fail profile loading.

- Only the raw RPC values `human` and `human:` (no name) are **normalized to `human:cli`**
  and receive the OD-74 human gate and timeout behavior; successful responses carry `source`
  and `source_normalized_from`. An explicit `human:<name>` (including `human:cli`) follows
  DF-02 agent behavior even though its display class is human. `source_class` is not authority.
  `session interactive-open --owner` does not normalize bare `human` or grant human command rights.
- `system` / `system:*` are rejected by both the CLI and the daemon
  (`error_code: SOURCE_RESERVED`) before anything is queued or written to the UART.
  Look-alikes such as `systemd:x` are unaffected.
- Any other unknown prefix (`codex`, `cli`, `agent`, ...) keeps the agent behavior.
- `cmd submit` responses and the `command` record of `cmd status` carry `source_class`
  (`human` or `agent`) for display only; it does not tell whether the raw RPC source received
  human authorization.

### Human Console Coexistence

The broker minicom wrapper is `serialwrap-minicom COMx`. The first human console
attached to an `ATTACHED` or `READY` session receives raw interactive ownership,
so arrow keys, Tab, and escape sequences behave like a direct minicom session.
When an agent submits a command, the daemon suspends human raw mode, runs the
agent command, then resumes the human console and flushes deferred input.

Human password TX is classified once at actor intake using a session-level prompt
generation. The writer keeps each input job intact and segments its WAL records:
secret bytes appear only in payload-free length META. A newline in the same chunk
may be included in that META length; a newline sent as its own job or chunk may
remain an ordinary TX payload. Bytes after the newline are ordinary TX payload.
Raw mode can produce one META per write (often one per key), while line-buffer
mode normally produces one for the submitted line.
The RX mask window opens before the writer attempts the first secret byte. While
it is open, every non-CR/LF RX byte becomes one `*`; line endings and byte order
are preserved. It ends after the input newline is written and the reader consumes
the next RX newline, or five seconds after that TX newline, and resets at a bridge
epoch boundary. DUT output is still masked while a would-block write has sent zero
bytes. If the reader consumes the echo line ending before the writer returns, that
boundary is missed and at most one additional RX line is masked. If the DUT sends
a non-echo line before the password echo, that line can end the window and the
later echo can be published in plaintext. A prompt that arrives after input has
already been typed cannot protect those earlier bytes.

Profiles without a matching `password_regex` or a recognized console unlock
prompt cannot classify the input as secret, so it may be logged in plaintext.

Foreground commands and file transfers share operation admission: competing direct
writers receive `SESSION_BUSY`; normal multi-client `command.submit` queue acceptance
is unchanged. A console joining during an operation can still observe output and use
the line broker, but raw ownership waits until admission reopens. Already-received
human raw input is deferred and replayed; FLASHING retains its input-drop policy.
See the [ownership contract and test boundaries](docs/refine/198-ownership-delivery.md).

```bash
serialwrap-minicom COM0
serialwrap session console-list --selector COM0
serialwrap session console-detach --selector COM0 --client-id <client_id>
```

### File Transfer

`file push` and `file pull` transfer files over UART using base64 chunks with
checksum verification:

```bash
serialwrap file push --selector COM0 --local ./probe.sh --remote /tmp/probe.sh
serialwrap file pull --selector COM0 --remote /etc/config/wireless --local ./wireless.bak
```

The session must be `READY`, and the target must provide `md5sum` plus a usable
`base64` or OpenSSL encoder/decoder. Transfer probes verify actual output before
choosing `base64` first or falling back to OpenSSL; command echo is not proof of
tool availability. Missing tools return `TARGET_DECODER_MISSING` (push) or
`TARGET_ENCODER_MISSING` (pull).

For a console with a measured line limit, set `max_console_line_chars` on the
profile template or target, for example `max_console_line_chars: 505`. The value
is a positive integer counting the complete command's UTF-8 bytes, excluding its
terminating newline; it is not a character-count or a platform default. Push
caps the requested chunk size after allowing for Base64 expansion and shell
overhead. Both directions also check probe, checksum, move and cleanup commands
as applicable; a budget too small for required commands returns
`CONSOLE_LINE_LIMIT_TOO_SMALL` before transmitting. An omitted template value
or `null` leaves the existing chunk setting (default 512 raw bytes) uncapped.
A target inherits an omitted value from its template; an explicit target `null`
clears that limit. A measured limit is still required on affected boards;
upgrading does not set every prpl console to 505.

In the Rust daemon, the same limit also applies to `cmd submit`: a command
whose UTF-8 length exceeds the session's `max_console_line_chars` is rejected
before anything is queued or transmitted, with `CMD_TOO_LONG` whose `limit` is
the profile value (the 16 KB broker limit reports `limit: 16384`). Without the
check such a command is truncated by the target, never reaches the prompt and
times out. Profiles that leave the value unset keep the old behaviour.

**Scope — small files only.** `file push` is meant for config files, scripts and
probes (tens of KB). A UART at 115200 baud tops out around 11 KB/s raw, and the
echo-ACK pacing below lowers that further, so an 81 MB firmware image would take
hours even on a perfectly stable link. Whenever the DUT is reachable over
SSH/TFTP/HTTP, move large files with SCP/TFTP and let serialwrap drive only the
control plane — `cmd submit` to trigger the board-side `scp`/`tftp`/`wget` and
watch the result. Reach for `file push` on a large file only as an explicit
fallback, after confirming the DUT has no network path at all, and record why.

Long command lines may exceed a console's input limit; #166 separately confirmed
missing Base64 tools and an approximately 505-byte limit on one prpl board.
Increasing the timeout cannot repair truncation. `file push` nevertheless
defaults to echo-ACK pacing (#161): each chunk line is sent in short slices,
and the next slice goes out only after the target's echo confirms the previous
one — the newline is sent only after the whole line is confirmed, so an echo
stall (`TRANSFER_ECHO_STALL`) means the command never executed and the push
can be safely retried. `--ack-mode {auto,echo,none}` controls this: `auto`
(default) paces when the bridge supports it, `echo` forces pacing, `none`
keeps the legacy full-line send (any other value is rejected with
`INVALID_ARGS`, at the RPC layer *and* at the `push_file()` module entry — an
unknown mode must never silently degrade to the unpaced path). Trade-off:
pacing costs throughput — a 1 MB push takes roughly 10–17 minutes; for urgent
transfers on a link known to have flow control, `--ack-mode none` restores the
fast path. The per-slice echo timeout floor is 5 s and the effective value is
derived from the profile's `timeout_s` (`max(profile.timeout_s, 5.0)`, same
spirit as #157's `chunk_timeout_s`), so boards with a widened `timeout_s` get a
proportionally wider echo window. It only bounds the failure path: when echo
arrives normally the wait returns immediately.

If the session is drained (release, recovery, clear, rebind), its bridge
generation moves on, or the transfer is cancelled while `file push`/`file pull`
is running, the transfer stops sending and returns (OD-62, mirroring BC-03):
`FLUSHED_BY_RECOVERY` when no byte of the transfer had reached the UART yet
(safe to retry once the session is `READY` again), or `COMMAND_ABORTED_IN_FLIGHT`
once at least one byte was written (do not retry blindly; check the target
first — a partial `/tmp/.sw_upload_*` may remain). `file push` attaches
`chunks_sent`/`chunks_total`. Like any command aborted in flight, the WAL then
gets a `command_aborted_in_flight` META record whose `cmd_id` is the transfer's
`ft-<8hex>` prefix (each sub-command's TX records use `ft-<8hex>-<step>`) and
whose `confirmed_tx_bytes` counts the whole transfer. In 0.3.2 these situations ended with
`TRANSFER_TIMEOUT` instead; a boot quiet window during the transfer still
returns `AUTOBOOT_QUIET` with `retry_after_s`.

### MCU Firmware Workflows

For external flash tools that need exclusive access to the raw UART, release the
device and reclaim it afterwards:

```bash
serialwrap device release --selector COM0 --source agent:flash --reason "flash CC2674"
ocp-mcu-upgrade -d /dev/ttyUSB1 -b 115200 -t 8 -e -s -i fw.bin
serialwrap device attach --selector COM0
```

Linux/WSL also supports the `/dev/ttyMCU` flash endpoint. The daemon remains the
only real-device reader, probes for the MCU BSL ACK, bridges the external
flasher only to the verified MCU line, and restores the session when flashing
finishes:

```bash
serialwrap mcu patterns
serialwrap mcu status
# Endpoint is <run-dir>/dev/ttyMCU (SERIALWRAP_RUN_DIR, default
# $XDG_RUNTIME_DIR/serialwrap; override with SERIALWRAP_TTYMCU_PATH). Point the flasher at it:
ocp-mcu-upgrade -d "$XDG_RUNTIME_DIR/serialwrap/dev/ttyMCU" -b 115200 -t 8 -e -s -i fw.bin
```

### Diagnostics and Recovery

When the session state is uncertain, use these diagnostics:

```bash
serialwrap session self-test --selector COM0
serialwrap doctor
serialwrap daemon status
```

`session self-test` is an optional, point-in-time diagnostic. It does not
reserve the target for the next RPC. A busy response (`SESSION_BUSY` or
`SESSION_INTERACTIVE_BUSY`) means no probe ran, not that the target is unhealthy.
Wait for foreground work or a background capture to end, or let the next
command end the capture under the existing rules. An executed Rust probe reports
`probe_evidence` (`tx_complete`, `execution_marker`, `probe_rc_zero`, and
`prompt_after_marker`); READY confirmation requires all four, including a prompt
after the execution marker. See [Self-test behavior](docs/self-test.md).

Common classifications include `OK`, `SESSION_BUSY`,
`SESSION_INTERACTIVE_BUSY`, `DEVICE_MISSING`,
`DEVICE_REBOUND_REQUIRED`, `BRIDGE_DOWN`, `VTTY_STALE`,
`TARGET_UNRESPONSIVE`, `LOGIN_REQUIRED`, `ATTACHED_NOT_READY`,
`REBOOTING`, `HUMAN_INTERACTIVE_ACTIVE`, `PASSTHROUGH`, `TRANSPORT_STALL`,
`AUTOBOOT_QUIET` (#130 — a boot quiet window is active; wait for it to
clear or expire, don't retry in a loop. Since #139 the same string is also
returned as a retryable `error_code` when an agent submits
`cmd submit` / `file push` / `file pull` during this transitional window —
zero UART side effects; resend once the session re-confirms `READY`.
Since #162 the gate is released only by an actual READY re-confirmation
(nonce probe, whose `\n` also consumes a pending askconsole activation
banner): window expiry or an RX prompt match alone no longer re-opens
agent commands. Observe the transitional state via the
`ready_reconfirm_pending` field in `session list`; a pending-only
rejection carries a fixed `retry_after_s` of `5.0`. The pending state is
**bounded**: after `READY_RECONFIRM_MAX_S` (300 s) or
`READY_RECONFIRM_MAX_ATTEMPTS` (5) failed confirmation probes it settles
into the **non-retryable** `READY_UNCONFIRMED` error — no `retry_after_s`,
`recommended_action: "self_test"` instead — so a caller's retry loop can
never spin on a "retryable" error that can never succeed), and
`RX_FLOOD` (#153 — the
console is being flooded (`rx_bytes_last_10s` above threshold); the probe
drowned, the target is not dead. Wait for the flood to drain — the daemon
auto-reprobes back to `READY` — instead of recovering/rebuilding the
session). A `TRANSPORT_STALL` `last_error` (#150) means TX works but zero
RX was seen for 30s+ and the probe got no echo at all: a suspected
USB/usbip read-endpoint stall (`urb stopped: -32` in host dmesg) that
serialwrap cannot self-heal — follow `last_error_detail` for the host-side
USB re-enumeration command, and check dmesg before power-cycling the DUT.
A session that has never received any RX since attach stays
`PROMPT_UNAVAILABLE` (it is not a stall). Rust 0.5.1 (BC-11) fills
`last_error_detail` only when a real probe was sent and failed, the raw RX
counters before and after it were both zero, and the session has no RX
history. The hint covers both TX/RX directions, ground, DUT power, console
port, baud, and host USB checks; zero RX alone does not identify the cause,
and a completed host write does not prove the DUT received it. A cancelled or
refused probe gets no hint. The frozen Python 0.4.x daemon continues to return
`null` for this detail.

Rust 0.5.1 also provides an independent, passive `transport_health` observation
for a live non-passthrough `ATTACHED` or `READY` bridge (BC-21 / #267).
After that bridge generation has received at least one non-empty raw RX, 60
seconds of silence adds `status: "rx_quiet"`. Independently, a qualifying TX
must have completed with confirmed bytes, without an RX read during that
write, and without an unknown outcome; 10 seconds after that observation
without a subsequent RX makes the status `"stall_suspected"`. The TX may
finish before the 60-second RX-silence threshold; the two thresholds are
separate conditions, not a required sequence. Only if no higher-priority
classification applies does self-test report `ok: true`,
`classification: "TRANSPORT_STALL"`, and
`recommended_action: "check_host_transport"` with the same snapshot in nested
`session.transport_health` and top-level `transport_health`; it does not add
`probe_ok` or transmit any diagnostic bytes. A terminal login error such as
`CREDENTIALS_UNRESOLVED` remains unchanged, and quiet without a qualifying TX
does not replace the normal self-test classification.

This passive result always has `corroboration: "not_collected"`: TX without RX
can also mean a powered-off or unresponsive target, so it is only a suspicion,
not proof of a USB stall. A trusted busid is used for host-side manual recovery
instructions when available; on Windows the hint refers to the device/USB
connection and never emits Linux `sysfs` commands. RX recovery, a new bridge
generation, or leaving the monitored `ATTACHED`/`READY` range clears the
observation; re-entry starts with fresh evidence without clearing the original
`last_error`, detail, reprobe data, or persistent state.

Use `recover` for unhealthy sessions:

```bash
serialwrap session recover --selector COM0
```

`recover` first tries to re-probe an attached bridge, then uses control
characters for a `READY` shell, and finally reattaches when the bridge is gone
but the device remains present.

When recovery demotes a session out of `READY` (or the session re-attaches),
queued commands that have not started yet are terminated with `status=error`
and `error_code: FLUSHED_BY_RECOVERY` (#128). Such a command was never sent to
the UART — resubmit it once the session is back to `READY`. The in-flight
command keeps running and is finalized by the worker with its real result.
Flushing also releases the per-session pending quota immediately, so stale
queue entries can no longer pin the session at `SESSION_QUEUE_FULL` until a
daemon restart.

All detach-class paths — recovery, `session clear`, device release, rebind,
hot unplug, re-attach — terminate not-yet-started commands with
`FLUSHED_BY_RECOVERY`; daemon shutdown uses `FLUSHED_BY_SHUTDOWN`. For Rust
0.5.1, queued but not-yet-sent commands may be retried after `READY`, but
in-flight `self_test`/`recover`/`interactive_open`/`interactive_send`
operations can also return this code after bytes may already have been sent;
verify side effects before retrying, and do not auto-resubmit just because the
code is `FLUSHED_BY_SHUTDOWN` (BC-06).

#### Attach and recovery errors (SC-34)

For a command-capable session that remains outside `READY` after attach, the
RPC error code is `SESSION_NOT_READY`; the response also includes top-level
`last_error` and `last_error_detail` fields (either may be null). A failed
`session.recover` REPROBE likewise reports `SESSION_NOT_READY` and these fields
when `recovered` is false. Read `last_error` to identify the cause. Follow the
session last-error guidance for terminal values such as
`CREDENTIALS_UNRESOLVED` or `BOOTLOADER_STUCK`; do not retry those blindly.
Temporary prompt or boot-window failures can be retried after checking session
state and reprobe progress.

Rust 0.5.1 (BC-20) keeps the existing bridge in `ATTACHED` after an approved
initial login/readiness failure, with `last_error` and `last_error_detail`
available and RX still flowing. Attach a human console through the broker to
finish manual login; agent commands remain rejected with `SESSION_NOT_READY`
and zero UART TX until a later non-force `session recover` validates the
configured nonce and prompt. This does not declare a stalled or flooded
transport healthy. Open, UART I/O, device-removal, unknown, and raised failures
keep their existing stop behavior. Python 0.4.x remains unchanged. See
[Login-failure console recovery](docs/login-failure-console-recovery.md).

For Rust 0.5.1, a detached session also retries an attach failure whose exact
`last_error` is `ATTACH_FAILED:FileNotFoundError`, but only while the device
remains in the manager's device list. The original failed attach is followed by
at most 10 automatic retries using the shared session reprobe budget and its
2/4/8/15-second backoff. Boot quiet, RX-idle, release, and other existing guards
still apply; blocked checks do not consume attempts, and there is no separate
hard deadline. `PermissionError`, `DeviceHeldError`, general `OSError`, and
other attach failures are not eligible. When retries are exhausted, the error
and `reprobe_exhausted` remain visible; use `session attach` or `session
recover`. A successful transition to `READY`, or a valid manual `session
attach`, `session recover`, or `device attach`, resets the shared budget. The
Python 0.4.x behavior remains unchanged.

#### Credential resolution (`CREDENTIALS_UNRESOLVED`, #140)

When a profile declares a credential source (`user_env`, `pass_env`, or
`env_file`) but resolution yields empty credentials — the `env_file` is
missing/unreadable/missing the key, and `os.environ` does not fill the gap —
the daemon no longer sends empty strings at the `Login:`/`Password:` prompt in a
silent `Login incorrect` loop. Instead the session enters the terminal
`last_error=CREDENTIALS_UNRESOLVED` state (distinct from `LOGIN_REQUIRED`, which
means the board simply awaits a manual login), does **not** auto-reprobe, and
emits a one-time log + WAL warning naming the **actual resolved absolute
`env_file` path** and the reason (`env_file_missing` / `env_file_unreadable` /
`key_absent`) — never the credential values. Profiles that declare no credential
source (passwordless/auto-login) are unaffected.

Rust 0.5.1 has a narrow exception for a missing `console_unlock_env`: if the
current shell prompt is visible, a manual attach/recover passively waits for RX
idle, re-checks the prompt, then uses the existing nonce READY check without
sending a secret. With no current prompt, it remains at
`CREDENTIALS_UNRESOLVED` with zero TX, sends no blank line, and does not retry
when later RX arrives. If Enter is needed to display the prompt, send it from
the human console, then run attach/recover manually. Python 0.4.x is unchanged.

Key gotcha — where the file must live: a relative `env_file` in a profile YAML
resolves against the **daemon's profile directory**, not your XDG
`~/.config/serialwrap/profiles/`. For a systemd-system install that directory is
`/etc/serialwrap/profiles/`; for a pipx/XDG install it is
`~/.config/serialwrap/profiles/`. The warning's absolute path shows exactly
where the daemon looked — put the credential file there. Recovery: add the
credentials at the correct path, then re-run `serialwrap session attach` (or
`session recover`) to re-resolve — this is a terminal state that never retries
on its own, so a manual attach/recover (or a daemon restart, which re-reads
`env_file`) is required.

#### Timeout semantics (#123)

Callers must handle RPC timeouts themselves — a CLI `TIMEOUT` only means the
CLI stopped waiting; the daemon-side operation may still complete successfully
afterwards. `session attach`, `session recover`, `session self-test`,
`session console-attach`, `device release`, `device attach`, `session clear`,
and `session bind` block on the daemon side (`session console-attach` can run
synchronously for tens of seconds): when `--timeout` is not given, the CLI
automatically applies a fixed
45 s floor instead of the general 5 s default. An explicit `--timeout` always
wins.

Honest note on that floor: the CLI cannot know the daemon-side profile's
`timeout_s` (some platforms, e.g. `bcm`, set 15 s+ with multi-stage
login/ready probing), which is what actually drives how long these operations
take — so 45 s is a generous constant, not a value derived from any
per-call parameter. (An earlier version tried to scale the floor with the
CLI-side `recover_timeout_s`/`probe_timeout_s` flags, but the daemon caps
those at 2 s internally, so values above that had no effect — that derivation
was retracted.) If an operation still times out, check the `TIMEOUT` error's
`daemon_reachable`/`daemon_busy` fields (below) and `session list` to see
whether the daemon is still working on it.

`TIMEOUT` errors now include `daemon_reachable` (from a fresh 1 s
`health.ping` probe) and, when reachable, a `daemon_busy` context
(`commands`/`sessions` counts from `health.status`), so callers can tell a
dead or disconnected daemon apart from a healthy daemon still working on a
long operation.

`--retries N` (default 0) enables exponential-backoff retries (0.5 s base,
×2, capped at 5 s per delay) on `TIMEOUT`/connect failure/`EMPTY_RESPONSE`
for idempotent read-only methods only (`session list`, `health.*`,
`device list`, ...); write methods are never retried automatically. Worst-case
total wall time for a whitelisted call is roughly
`(retries + 1) × timeout_s + sum of the (capped) backoff delays`.

#### U-Boot autoboot protection (boot quiet window, #130)

When a DUT reboots, any byte received during U-Boot's
`Hit any key to stop autoboot` countdown interrupts boot and strands the board
at the bootloader prompt (`=> `). The daemon now guards this window natively —
no caller action required:

- **Armed** the moment an agent submits a reboot-class command (before any
  banner), and whenever RX shows a boot banner (`U-Boot` version line or the
  autoboot countdown line — this also covers spontaneous/power-cycle reboots).
- **Effect**: while active (180 s default), every automatic `source=system`
  probe TX is gated — reboot recovery loop, readiness reprobe, attach probe
  (`attach_session`'s `ATTACHED`-branch probe and `recover_session`'s
  `ATTACHED`-branch reprobe share one probe entry point, gated at that single
  point), the forced CTRL_C/CTRL_D keystrokes sent after a command timeout,
  and `session self-test`'s READY-branch verified execution probe (reported back as
  classification `AUTOBOOT_QUIET`). The daemon waits passively on RX instead.
  `session list` exposes the remaining time as `boot_quiet_remaining_s`.
- **Released** immediately when RX matches the session's `login_regex` /
  `prompt_regex`, or the profile's optional `boot_done_regex` (boot-complete
  signal) — recovery resumes at once and the session returns to `READY`
  automatically; otherwise it expires after 180 s. The shipped `prpl-template`
  sets `boot_done_regex` to the askconsole line "`Please press Enter to
  activate this console`", which matches neither of the other two; without it
  the window can only expire (measured: askconsole appears ~18 s after the
  U-Boot banner, so READY otherwise waits the full 180 s).
  Exception: if the matched line is itself one of the session's
  `bootloader_prompts` (e.g. U-Boot's own `=> `), it is *not* treated as
  boot-complete and the window stays active — a loosely written
  `prompt_regex` (e.g. `[>#]\s*$`) would otherwise misfire on the bootloader's
  own prompt and clear the window at the worst possible moment.
  (#162: release/expiry only ends the **TX-silence** dimension; the explicit
  agent-command gate is released separately by READY re-confirmation, see
  below.)
- **Never gated**: human console bytes and interactive lease TX.
  Deliberately entering the bootloader (e.g. #114) still works.
- **Explicit agent commands** (#139 two-layer gate; since #162 the release
  is bound to READY re-confirmation): the window still does not demote
  `session.state`, but `cmd submit` / `file push` / `file pull` are rejected
  with a retryable **`AUTOBOOT_QUIET`** `error_code` during the transitional
  state where the window has been armed and the session has *not*
  re-confirmed `READY` (i.e. a suspected spontaneous reboot while the state
  nominally reads `READY`). The rejection is immediate and has zero UART
  side effects (previously those bytes landed in the autoboot countdown and
  the command died 10 s later as `PROMPT_TIMEOUT`). **Since #162 the gate is
  cleared only by an actual READY re-confirmation** (attach probe / reboot
  recovery / a self-test with complete execution evidence — note the 2 s prompt-return after
  a `reboot` command is **not** a confirmation point: prpl/OpenWrt's `reboot`
  is asynchronous, the shell reprints its prompt within milliseconds while
  the board really is rebooting): window expiry or an RX prompt match alone no longer
  re-opens agent commands — prpl/OpenWrt askconsole parks the console at
  "`Please press Enter to activate this console`", which matches neither
  `login_regex` nor `prompt_regex`; releasing on expiry would let the first
  agent command's `\n` trigger the activation, the command itself be
  swallowed by askfirst, and its stdout capture the activation banner (the
  #162 root cause). After the window ends, the reprobe engine automatically
  issues one confirmation probe once RX has been idle (`\n` + nonce, which
  **also consumes the askconsole activation banner**); after confirmation,
  explicit agent commands always pass. Observe the transitional state via
  `ready_reconfirm_pending` in `session list`; a pending-only rejection
  carries a fixed `retry_after_s` of `5.0`. The pending state is **bounded**
  (`READY_RECONFIRM_MAX_S` = 300 s / `READY_RECONFIRM_MAX_ATTEMPTS` = 5,
  observable via `ready_reconfirm_remaining_s` and `ready_reconfirm_failed`);
  once it expires, all four gates return the non-retryable
  `READY_UNCONFIRMED` with `recommended_action: "self_test"`. If a readiness
  probe fails while the RX tail shows a bootloader prompt, the session's
  `last_error` becomes `BOOTLOADER_STUCK` and `self-test` / `recover` report
  `classification: "BOOTLOADER"` with `recommended_action:
  "recover_interactive"` — an explicit, actionable terminal state instead of
  the old silent give-up. To deliberately drive the
  bootloader, use `interactive-open --allow-attached` (#114), which is
  never gated.
- If a board does end up stuck in the bootloader, `prpl-template` now defines
  `bootloader_prompts` (`=> `, `U-Boot> `), so the
  `interactive-open --allow-attached` recovery lease can type `boot` to escape.
  Should a live `profiles/*.yaml` predate that field (configuration drift),
  detection falls back to `UBOOT_FALLBACK_PROMPTS` (`=> `, `U-Boot> `, `CFE> `)
  so it never becomes a silent no-op; `serialwrap doctor` reports the drift as
  the advisory `profile_bootloader_prompts` check.
  With #114 that same lease can also be opened **during the autoboot countdown
  itself**: when the session is `ATTACHED` and the RX tail shows a boot banner
  (`Hit any key to stop autoboot` / a `U-Boot` version line) rather than a
  settled `bootloader_prompts` line, `interactive-open --allow-attached` still
  grants the recovery lease and marks the response `boot_interrupt: true`. An
  agent that flashed bad firmware — and would otherwise watch the board autoboot
  the broken image — can grab this window, hammer keys via `interactive-send` to
  stop autoboot at `=> `, then drive U-Boot to reflash. The lease's TX is never
  gated by the boot quiet window (#130), so keystrokes land during the
  countdown. A plain bootloader-prompt hit omits `boot_interrupt` (additive,
  backward compatible).

### Logs and Evidence

For CLI-only RPC diagnostics, run `serialwrap -v session list` (`-vv` selects
DEBUG), or set `SERIALWRAP_LOG_LEVEL=INFO` when no verbosity flag is given.
The dedicated stderr trace reports endpoint source, method, duration, last-request
errno and existing retry count; stdout JSON and default quiet output stay unchanged.
Unix paths and non-loopback TCP endpoints are hashed; trace excludes command,
parameters, response bodies and UART payload. Existing error messages are unchanged
and may still contain paths. Enabling trace adds no RPC, probe or retry; it is not
daemon file logging. See the [CLI trace contract](docs/refine/198-cli-trace-delivery.md).

Default output paths:

| File | Purpose |
|---|---|
| `~/.local/state/serialwrap/wal/raw.wal.ndjson` | Authoritative append-only UART event log |
| `~/.local/state/serialwrap/wal/raw.mirror.log` | Human-readable text mirror |
| `~/.local/state/serialwrap/state.json` | Persistent aliases and binding overrides |
| `~/b-log/{COM}_{YYMMDD}-{HHMMSS}.log` | Agent-triggered focused session capture |

Useful commands:

```bash
serialwrap session log-start --selector COM0
serialwrap session log-stop --selector COM0
serialwrap log tail-text --selector COM0 --limit 200                 # latest mode (default): newest 200 records
serialwrap log tail-text --selector COM0 --from-seq 100 --limit 200  # range mode: incremental read from seq > 100
serialwrap wal export --from-seq 0 --limit 500
serialwrap wal reset
```

`log tail-raw` / `log tail-text` responses carry `from_seq` / `last_seq` /
`current_seq` / `returned` / `truncated` metadata (#124); `returned` counts WAL
records for `tail-raw` and text lines for `tail-text`. Queries and the
`truncated` flag only cover the **current** `raw.wal.ndjson`: records rotated
into `raw.wal.ndjson.<ts>` archives are not scanned — right after a rotation,
latest mode may return fewer than `--limit` records with `truncated=false`;
read the archive files directly if you need older records (`log tail-*` and
`wal export` both read the current file only).

`WAL_MISSING` (#189): if the WAL file is gone while `current_seq > 0` — records
were written and the audit trail has since been removed, typically because an
external tool deleted the WAL directory — `log tail-raw` / `log tail-text` /
`wal export` return `ok: false` with `error_code: "WAL_MISSING"` and the actual
`wal_path`, instead of `ok: true` plus an empty array. Every response (success
or not) carries `wal_path` and `wal_file_exists` so a caller can tell "queried
fine, no matching records" apart from "the audit file is gone". A brand-new
daemon that has not written anything yet (`current_seq == 0`) is not an error.
The daemon recreates a deleted WAL directory on its next append and logs a
warning; records written while it was missing are unrecoverable. `wal export`
additionally reports `available_from_seq` and `rotated_out`, so a range that
predates the current file is stated explicitly rather than coming back empty.
`serialwrap doctor`'s `wal_writable` check verifies the directory really exists
and is writable — unlike `wal_dir`, which compares the daemon's actual path
with the CLI's effective configuration and is advisory.

`~/b-log` is **not** the WAL — it only holds agent-triggered on-demand session
captures. The authoritative WAL directory is resolved in this order:
`SERIALWRAP_WAL_DIR` in the daemon's environment, the top-level `wal_dir` in
the config file, then `~/.local/state/serialwrap/wal/`. A config-relative path
is relative to the config file's directory, and `~` is expanded. Shell,
on-demand, systemd-user, systemd-system, and Windows scheduled-task launches
use the same rule. A shell-only environment override may intentionally differ
from a supervised daemon; to keep every launch mode on one path, put
`wal_dir: ~/wal-archive` (or an absolute path) in `config.yaml`.
When the daemon copies a system fallback config to a new user config, it resolves
a relative `wal_dir` against the system config directory and writes the absolute
path; `~` is expanded at copy time. Absolute `wal_dir` values are preserved.
On Windows, a drive-relative value uses that drive's native current directory;
the copied config stores the resulting fully qualified path.
Relative paths the user enters later are resolved against the current config's
directory.
`setup`, supervision-mode changes, update, and rollback preserve this key.
Run `serialwrap daemon status` (`wal_path`/`mirror_path` fields) or
`serialwrap doctor` (`wal_dir`) to see and compare the *live* daemon path.

Before each automatic-login or console-unlock secret is sent, the reader starts
content-based echo masking. An exact secret match is replaced with the same
number of `*` characters before WAL and downstream RX publication. A trailing
byte sequence that may still be the beginning of the secret is held back from
publication and prompt matching until later bytes prove a mismatch; it is never
released just because time passed. If the login flow ends while such a prefix
is unresolved, it is released as `*` characters. The first complete secret
match stops masking. Secret TX is recorded without secret payload. If the secret equals the prompt, or the secret begins with
the prompt and the DUT does not echo it, the prompt can be masked or held, so
login ends with the existing prompt-timeout error. Echoed overlapping prompts
continue to work. WAL metadata records the secret byte length.

For manual human input, the writer keeps each input job intact and segments WAL
records at the classified secret boundary. Secret bytes are recorded only in a
payload-free META with their length and `human:<client_id>` source. A newline in
the same chunk may be included in the META length; a newline sent as its own job
or chunk may remain a TX payload. Bytes after it remain ordinary TX payload. Raw
mode can produce one META per write, while line-buffer mode normally produces one
per submitted line. The RX mask window opens before the writer attempts the first
secret byte; while open, every non-CR/LF RX byte is replaced with one `*` before
WAL and downstream publication. Line endings and byte order are preserved. The
window ends after the input newline is written and the reader consumes the next RX
newline, or five seconds after the TX newline; a bridge epoch change clears it.
Output during a would-block write is masked even when zero bytes have been sent.
If the reader consumes the echo line ending before the writer returns, the window
misses that boundary and can mask at most one additional RX line. A non-echo line
that arrives before the password echo can end the window, allowing the later echo
to be published in plaintext. Input typed before the prompt reaches the console is
outside the window and cannot be masked retroactively. A profile without a
matching `password_regex` or recognized console unlock prompt cannot classify the
input as secret, so it may be logged in plaintext.

### Windows Support

Windows uses pyserial for `COMx` access and a loopback TCP RPC endpoint instead
of Unix sockets (default `tcp://127.0.0.1:48700`; the CLI targets it
automatically, no `--endpoint` needed, #131). Each session exposes a human
console as a loopback TCP listener that speaks **Telnet** — connect with
TeraTerm (Service: Telnet) or PuTTY (Telnet) for char-at-a-time interaction
with remote echo; the `host:port` is shown as `console_endpoint` in
`session list`. The first Telnet console holds raw ownership just like a
`console-attach`ed minicom on Linux. In the Rust 0.5.1 daemon (BC-23), a
session-layer mirror lease makes `self-test` report `human_attached` /
`human_active`, applies idle soft-preempt and reprobe deferral, and preserves
agent interactive arbitration. A default line `command.submit` with bare
`--source human` finishes with `SESSION_INTERACTIVE_BUSY` and no UART write
while that human lease exists. An explicit `session.interactive_close` for a still-registered TCP client's
human lease, whether a mirror or regular lease, prevents sync from immediately
recreating its mirror. Existing grant paths clear that revocation for the
console's current lifetime and keep their pre-package lease representation;
`interactive_open` remains a regular `Insert` lease without a mirror marker. Detach, EOF, stale pruning and release close-all clear revocation when
the lifetime leaves the session console table, without waiting for EOF. During
flash, handoff or release guards, TCP
mirror leases are not created, replayed or promoted; existing mirror records
are removed through the sync path while raw ownership and input routing follow
the pre-package Rust behavior. After a guard opens, a TCP human may briefly
have no mirror lease until the next sync, and agent commands follow the
existing arbitration. PTY and Python behavior are unchanged. `file.push` and
`file.pull` keep their agent execution policy and normal transfer gates (#275).
This package verifies Linux native TCP with fake UART/WAL only; native Windows
and TeraTerm smoke are scheduled separately.

```powershell
serialwrap.exe daemon start        # spawns serialwrapd.exe detached, binds tcp loopback
serialwrap.exe daemon status
serialwrap.exe session list        # per-session "console_endpoint": "127.0.0.1:<port>"
serialwrap.exe cmd submit --selector COM0 --cmd "ver"
serialwrap.exe doctor              # Windows-aware checks (pyserial/PATH/endpoint/COM enumeration)
serialwrap.exe skill --platform windows   # print the full Windows operating guide
```

On Windows, MCU flashing should use `device release` / `device attach`; the
Linux `/dev/ttyMCU` PTY bridge model is not used.

#### Rust daemon console backend (Slice 2.2)

The Rust daemon picks the human console transport per platform: PTY on
Linux/WSL, the loopback Telnet listener on Windows. `SERIALWRAP_CONSOLE_BACKEND`
(`auto` / `pty` / `tcp`, case-insensitive) overrides the choice; `tcp` on Linux
uses the same Telnet listener as Windows (one ephemeral `127.0.0.1` port per
bridge, re-bound after every recover/clear), `session console-attach` then
returns `{"client_id": null, "endpoint": "127.0.0.1:<port>", "transport": "tcp",
"protocol": "telnet"}` without opening a lease, and every `session list` row
carries `console_endpoint`. The listener binds `127.0.0.1` only: **any local
user on the same machine can connect** (OD-12 trust scope); deploy on a
single-user workstation. Optional com0com serial consoles are configured in
`config.yaml` under `windows.serial_console` (`{<DUT COM>: {console_port,
peer_port}}`); after the matching DUT bridge and TCP listener are ready, the
daemon opens `console_port` and a terminal connects to `peer_port`. Both ports
are excluded from device enumeration, a malformed value is ignored with one
WARNING. TCP `session console-attach` remains socket-backed and does not open a
human lease (OD-85).

#### Windows release bundle (zip)

Each GitHub Release can carry `serialwrap-<version>-windows-x86_64.zip` next to
the Linux tarball (built on GitHub-hosted `windows-latest`; the `SHA256SUMS`
asset lists both). Since 0.5.0 both the CLI and the daemon in the zip are Rust
(`serialwrapd.exe`; 0.4.1 shipped the Python daemon). The zip still carries a
private CPython 3.12.3 runtime (`py\`, with PyYAML, pyserial, and `sw_core`),
so no system Python is needed.
It is **not code-signed** (SmartScreen may warn; verify the SHA-256 instead) and
does **not** include com0com. Install (PowerShell):

```powershell
# 1. verify the download against SHA256SUMS
(Get-FileHash .\serialwrap-<version>-windows-x86_64.zip -Algorithm SHA256).Hash.ToLower()
# 2. extract anywhere temporary, then run setup from the versioned bin\ directory
Expand-Archive .\serialwrap-<version>-windows-x86_64.zip -DestinationPath $env:TEMP\swinst
& $env:TEMP\swinst\serialwrap-<version>-windows-x86_64\versions\<version>\bin\serialwrap.exe setup --on-demand
# 3. the install root is %LOCALAPPDATA%\Programs\serialwrap; add its bin\ to PATH
serialwrap.exe --version; serialwrap.exe doctor
```

Run `setup` from `versions\<version>\bin\serialwrap.exe` (that is the copy that
sits next to `release-manifest.json`); the top-level `bin\` copy is only a
stable entry. `setup --windows-task` selects Task Scheduler supervision. The PyInstaller
`serialwrap.exe` / `serialwrapd.exe` assets are still published for existing
users. A past tag can be backfilled with the release workflow's
`workflow_dispatch` (input: tag).

Windows `setup` and upgrades probe the selected local RPC port before daemon
startup. Local management resolves the endpoint in this order: explicit
`--endpoint` / `--socket`, `SERIALWRAP_ENDPOINT` / `SERIALWRAP_TCP_PORT`,
`config.yaml` `socket_path`, then the built-in default; TCP endpoints must use
loopback. If the built-in port `48700` cannot bind, setup checks `48701` through
`49151` from low to high, saves the selected endpoint to `socket_path`, and uses
that same port for the scheduled task and daemon. A port explicitly set in the
environment or config is never changed automatically; setup fails with a
recovery hint. Check Windows excluded ranges with
`netsh int ipv4 show excludedportrange protocol=tcp`. A daemon bind failure at
runtime also prints this diagnostic and points to `socket_path` or
`SERIALWRAP_TCP_PORT`, without changing ports. If setup's health ping times out,
it checks the singleton lock: a held lock prevents a second daemon from being
started, while an acquired and released lock confirms the daemon is stopped.
Update, rollback, and supervision-mode changes preserve the selected
`socket_path`. Config rollback preserves content, mode and owner/group, but does
not preserve POSIX ACLs or extended attributes; reapply them after rollback if
you use them.

#### Optional com0com component

A Windows bundle can include the signed com0com 3.0.0.0 virtual serial driver as
an optional component (the published release zip does not, OD-78). It is not selected by default, and the normal serialwrap
install or update does not require administrator rights. Run
`serialwrap setup --with-com0com` to install the default COM20/COM21 pair; only
the bundled helper requests UAC elevation. Run `serialwrap setup
--remove-com0com` to remove that pair. Declining UAC or a helper failure leaves
the base installation successful and is reported under
`optional_components.com0com`. The driver remains experimental until the
remaining Spike 1 checks pass with HVCI enabled. The bundle includes the GPLv2
license, the com0com 3.0.0.0 source link, and a written source offer.

### Remote Support

When an FAE engineer overseas (a US/EU telecom customer site) uses serialwrap
to reach a DUT, RD in Taiwan can use `serialwrap remote` to let an agent issue
commands to the remote daemon: a pure CLI convenience layer that shells out to
the system `ssh` to build an `-R` (reverse/expose, default) or `-L`
(forward/connect, relay/double-NAT) tunnel, running detached in the
background. **The daemon itself is unchanged**, and no separate `socat` is
needed — `ssh -R` can forward a remote TCP port directly to a local AF_UNIX
socket (OpenSSH >= 6.7).

#### Responsibility boundary: reachability is not serialwrap's job

`serialwrap remote` does **not** implement NAT traversal. It creates, verifies
and manages the lifecycle of an SSH forward on a target that is *already*
reachable. Where that reachability comes from — a routable address, a corporate
LAN, an SSH jump host, or an overlay/private network (Cloudflare Zero Trust
private network, Tailscale, WireGuard, ZeroTier, a site-to-site VPN) — is
outside serialwrap's concern. All it needs is an `ssh_target` the system `ssh`
can connect to.

```
serialwrap RPC          session / command / file / log
      |
serialwrap remote       -R / -L / lifecycle / readiness / registry
      |
reachability provider   LAN / Cloudflare / Tailscale / WireGuard / VPN / jump host
      |
physical network        NAT / CGNAT / corporate LAN / firewall
```

Provider-specific detail belongs in `ssh_config` (a host alias, `ProxyJump`) or
in `--ssh-opt`, never in serialwrap's own CLI. There is deliberately no
`--cloudflare` / `--tailscale` flag and no provider SDK or runtime dependency:
auth, routing, DNS and device policy already live with the provider, and
swapping providers must not require a serialwrap code change.

#### Topology 1 (preferred): the agent host is reachable — `-R` lands on it directly

```
[FAE site, running serialwrapd]                       [Taiwan RD / agent host]
serialwrap remote tester@AGENT_HOST:7777  --ssh -R-->  tcp://127.0.0.1:7777
(-R: reverse-push the local daemon socket to the peer)  serialwrap --endpoint tcp://127.0.0.1:7777
```

An overlay/private network is a perfectly good source of that reachability, and
with one in place this stays the normal topology **even across a double NAT** —
no relay and no paired `-L`:

```bash
# UART host
serialwrap remote --autossh agent:7777

# agent
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

`--autossh` keeps the ssh transport alive across drops; the overlay's own
reconnect is the provider's business, not serialwrap's.

#### Topology 2: the UART host is reachable — the agent pulls with `-L` (no `-R`, no relay)

The mirror image of topology 1, and usually the right shape for "a developer wants
to reach a bench that sits behind NAT": whatever provides reachability lets the
**agent** ssh **into** the UART host, so the agent pulls the daemon socket back to
its own loopback. The UART host runs no `serialwrap remote` at all.

```bash
# agent host (the developer's machine) — nothing runs on the UART host
serialwrap remote -L --remote-socket /run/serialwrap/serialwrapd.sock tester@dut:7777
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

Take the `--remote-socket` path from `serialwrap daemon status` on the UART host
(`<run-dir>/serialwrapd.sock`); it is that daemon's own socket, so the ssh user must
be in the group that owns it (0660) or the forward comes up while `health.ping`
never succeeds and readiness stays `starting`. Combined with an SSH-over-overlay
provider this gives an outbound-only path on both ends — the shape remote-desktop
tools use — without operating a relay of your own. Verified end to end by the
`agent_pull` docker topology (`tools/docker/remote_tunnel_test.sh`, realhw case
`rm-topo-agent-pull`).

#### Topology 3 (fallback): double NAT with no reachability provider — public relay

When neither side can reach the other at all, both dial out to a relay both can
reach: the UART host pushes with `-R`, the agent pulls with `-L` (below).

```
UART host  -- ssh -R -->  public relay  <-- ssh -L --  agent
```

This is the fallback for "no overlay, no route" — not the only way to cross a
double NAT. The `-R` listener keeps the same trust boundary in both topologies
(loopback bind, or a remote unix socket with `--remote-socket`).

#### UART host side: open the tunnel (one line)

```bash
# -R is the default: reverse-push the local daemon to 127.0.0.1:7777 on tester@AGENT_OR_RELAY
serialwrap remote tester@AGENT_OR_RELAY:7777
```

`serialwrap remote` (`sw_core/remote_tunnel.py`) behavior:

- **Background daemonization**: `ssh` / `--autossh` runs in its own process
  group in the background; the command returns immediately.
- **flock registry**: state lives under `<run-dir>/remote/` (`<port>.json` +
  a `cm-<port>` ssh control socket), serialized with a cross-process file lock
  (`flock` on POSIX, `LockFileEx` on Windows) so concurrent tunnel operations don't race.
- **Readiness confirmation**: returns `status`: `active` = verified and
  ready; `starting` = timed out (default 10s, tunable via `--ready-timeout`)
  but the process is still alive and not yet confirmed — query
  `serialwrap remote` again or retry.
- **Idempotency / conflict detection**: re-running against the same port with
  the same identity (a hash of role/target/port/local/remote_socket/via/
  ssh-opt, etc.) is an `already_running` no-op; a different identity is
  rejected with `TUNNEL_CONFLICT` (so you can't accidentally hijack someone
  else's tunnel or collide on a port).

#### Agent-side connection

- **Direct** (the agent host is the ssh peer above):
  ```bash
  serialwrap --endpoint tcp://127.0.0.1:7777 session list
  serialwrap --endpoint tcp://127.0.0.1:7777 cmd submit --selector COM0 --cmd "uname -a"
  ```
- **Relay / double NAT** (agent and UART host can't reach each other; both
  dial out to a relay): the agent side first runs
  ```bash
  serialwrap remote -L tester@RELAY:7777   # connect: pull relay's 7777 back to local loopback
  ```
  and uses the returned `endpoint` (`tcp://127.0.0.1:7777` by default, or
  whatever port `--local` specified) as `--endpoint`.

#### Worked example: Cloudflare as the reachability provider (double NAT, no self-hosted relay)

The situation this solves: the agent (Claude Code, TestPilot, a script) runs on
**your** machine and drives a bench through your *local* `serialwrap` CLI; both
machines sit behind NAT; you do not want an overlay client or a system-wide ssh
relationship to the bench on your machine — only the ssh that `serialwrap remote`
spawns should reach it; and you do not want to operate a relay VPS.

This is topology 2 (agent-pull) with Cloudflare Tunnel making the bench's `sshd`
reachable by hostname. The bench runs `cloudflared`, **not** `serialwrap remote`.
On your machine `cloudflared` is only a per-connection `ProxyCommand` helper handed
to serialwrap's ssh via `--ssh-opt` — no TUN, no route, nothing resident — which is
why it goes in `--ssh-opt` rather than `~/.ssh/config`. Both ends make outbound
connections only, so double NAT is irrelevant.

Two routes on the bench; the command on your machine is the same for both.

**Route A — Quick Tunnel.** No Cloudflare account, no domain. The hostname
changes on every restart (like a tmate token) and there is no SLA — fine for a
development bench.

```bash
# bench — keep it running (e.g. in tmux). Prints something like
#   https://england-diesel-bras-belle.trycloudflare.com
# Use only the hostname part and drop the "https://" — an ssh target is a
# hostname, not a URL.
#
# --config with an EMPTY file is not optional if this bench already runs a
# Named Tunnel: cloudflared's default search path includes
# /etc/cloudflared/config.yml, so a bare `tunnel --url` silently inherits that
# file's `tunnel:`/`credentials-file:` and starts a SECOND CONNECTOR FOR YOUR
# NAMED TUNNEL instead of a Quick Tunnel. It still prints a trycloudflare
# hostname, but that hostname refuses the proxy handshake ("websocket: bad
# handshake" from both `access ssh` and `access tcp`) — and meanwhile the edge
# load-balances your production hostname across the extra replica.
# Check the startup line: `Settings: map[...]` must NOT contain cred-file.
: > /tmp/qt-empty.yml
cloudflared --config /tmp/qt-empty.yml tunnel --url ssh://localhost:22
```

Route A was run end to end on 2026-09-21 with cloudflared 2026.9.1 against the
same bench as Route B: plain ssh through the Quick Tunnel ≈ 2.4 s, `serialwrap
remote -L` reached `status: active` on the first try in ≈ 2.8 s, and
`cmd submit` returned real UART output. `cloudflared access ssh` needs no
account and no Access for a `*.trycloudflare.com` hostname. The inherited-config
trap above is the only place the walkthrough differed from what actually
happened.

**Route B — Named Tunnel, without Access.** Needs a domain in your Cloudflare
account; gives a stable hostname.

```bash
# bench, one-time
# browser: sign in, then SELECT THE ZONE and click Authorize — only then does
# ~/.cloudflared/cert.pem appear; until it does, cloudflared just keeps printing
# "Waiting for login..." (signing in to the account alone is not enough)
cloudflared tunnel login
cloudflared tunnel create serialwrap-bench                 # prints <UUID>
cloudflared tunnel route dns serialwrap-bench dut.example.com
cat > ~/.cloudflared/config.yml <<EOF
tunnel: <UUID>
credentials-file: /home/<you>/.cloudflared/<UUID>.json
ingress:
  - hostname: dut.example.com
    service: ssh://localhost:22
  - service: http_status:404
EOF

# bench, keep it running — in tmux…
cloudflared tunnel run serialwrap-bench
# …or as a boot-time service. Under sudo, `~` is /root, so a bare
# `service install` fails with "Cannot determine default configuration path":
# put the config and the tunnel credentials under /etc/cloudflared and name
# the config explicitly with --config.
sudo mkdir -p /etc/cloudflared
sudo install -m 600 ~/.cloudflared/<UUID>.json /etc/cloudflared/<UUID>.json
sed 's#^credentials-file:.*#credentials-file: /etc/cloudflared/<UUID>.json#' \
  ~/.cloudflared/config.yml | sudo tee /etc/cloudflared/config.yml >/dev/null
sudo cloudflared --config /etc/cloudflared/config.yml service install
sudo journalctl -u cloudflared -n 5 -o cat        # expect "Registered tunnel connection"
```

Route B was run end to end on 2026-09-16 with cloudflared 2026.9.1 on a WSL2
Ubuntu 24.04 bench: plain ssh round trip through the Tunnel ≈ 3 s, and
`cmd submit` over `serialwrap remote -L` returned real UART output. The two
comments above are the only places the walkthrough differed from what actually
happened.

**Your machine** — identical for both routes; substitute the hostname.
(`cloudflared access ssh` is simply the name of the cloudflared subcommand that
proxies ssh through a Tunnel; using it does **not** turn on Cloudflare Access, the
identity-policy product — neither route here enables that.)

```bash
serialwrap remote -L --autossh \
  --remote-socket /run/serialwrap/serialwrapd.sock \
  --ssh-opt=-o --ssh-opt='ProxyCommand=cloudflared access ssh --hostname %h' \
  tester@dut.example.com:7777

serialwrap --endpoint tcp://127.0.0.1:7777 session list
serialwrap --endpoint tcp://127.0.0.1:7777 cmd submit --selector COM0 --cmd "uname -a" --source agent:me
```

| | Quick Tunnel | Named Tunnel (no Access) |
|---|---|---|
| Needs | nothing — not even an account | a domain in your Cloudflare account |
| One-time bench setup | none | `login` → `create` → `route dns` → `config.yml` |
| Hostname | rotates on restart | stable (so `--autossh` is worth it) |
| Auth | ssh keys only | ssh keys only |
| `BatchMode` / token expiry | n/a | n/a — no Access, so no token |

One-time prerequisites on the bench, identical for both routes: `sshd` running
with `PasswordAuthentication no` (the hostname is publicly reachable — your key is
the only gate), your public key in `tester`'s `authorized_keys`, and `tester` in
the group that owns the daemon socket (`dialout` on the default systemd-system
install; the socket is `0660`). Take `--remote-socket` from the bench's
`~/.config/serialwrap/config.yaml` (`socket_path`); `/run/serialwrap/serialwrapd.sock`
is the systemd-system default.

Check the milestone with plain ssh before involving serialwrap — if this prints the
bench's hostname, the `serialwrap remote` line above will work; if it does not, the
problem is in the cloudflared/sshd layer, not in serialwrap:

```bash
ssh -o 'ProxyCommand=cloudflared access ssh --hostname %h' tester@dut.example.com hostname
```

Deliberately not covered: putting Cloudflare Access in front of the hostname. Access
is built for publishing a service to an organisation under identity policy; for "me
reaching my own bench" it is the wrong size, and its browser-login token expires —
which collides with serialwrap's forced `BatchMode=yes` and fails silently. If you
add Access later, use a service token (`cloudflared access ssh --service-token-id …
--service-token-secret …`).

For orientation: a self-hosted relay (topology 3) is functionally equivalent — the
only difference is who runs the rendezvous. tmate is the same "someone else runs the
relay, a random token to meet" model, but it bridges a terminal, not a socket, so it
serves the agent-on-the-bench case and not this one.

#### Bench codes: `connect <code>` instead of the long line

Everything above works, but the command you actually type every day is long
enough to keep in a note file, and it encodes the bench's identity (user, host,
socket, key, ProxyCommand) inline. The bench-code layer moves that identity into
a config file so the daily command becomes one word — the AnyDesk shape: **one
bench, one code that never changes.**

```bash
serialwrap connect eit-test                       # open the tunnel for that code
serialwrap --bench eit-test session list          # address it by code, no --endpoint
serialwrap --bench eit-test cmd submit --selector COM0 --cmd "uname -a" --source agent:me
serialwrap benches                                # what codes exist, and are they up
serialwrap connect eit-test --close               # tear it down
```

`connect` is a thin wrapper: it resolves the code, expands it into the exact
`remote -L` argv shown earlier and reuses the same spawn path. Nothing about the
transport or the security model changes — it is still ssh with your key.

**`benches.yaml`** lives at `~/.config/serialwrap/benches.yaml` (override with
`SERIALWRAP_BENCHES_FILE`; `SERIALWRAP_CONFIG_DIR` and `XDG_CONFIG_HOME` are both
honoured). All five per-bench keys are **required** — there are no optional
fields, so a half-written entry fails loudly instead of silently defaulting:

```yaml
benches:
  eit-test:                                        # the code — your choice, this is the alias
    target: eit@eit-test.example.com               # user@host; the user is yours to maintain
    remote_socket: /tmp/serialwrap/serialwrapd.sock  # the bench's own daemon socket
    local_port: 7777                               # loopback port on your machine
    ssh_opts:
      - "-o"
      - "ProxyCommand=cloudflared access ssh --hostname %h"
      - "-i"
      - "~/.ssh/id_ed25519_serialwrap_bench"
    autossh: true
```

| key | type | meaning |
|---|---|---|
| `target` | `user@host` | ssh target. **The username is maintained here, by you** — serialwrap never infers it and never substitutes the current user. |
| `remote_socket` | path | the daemon socket *on the bench*; take it from that machine's `config.yaml` (`socket_path`) or `serialwrap daemon status` |
| `local_port` | 1–65535 | loopback port the tunnel lands on locally |
| `ssh_opts` | list of strings | passed through to ssh verbatim, one list item per argv element |
| `autossh` | bool | keep the ssh transport alive across drops |

The schema is **provider-neutral by construction**: the loader rejects any key
outside that set, so a `cloudflare:` or `tailscale:` block is a load error, not a
silently ignored field. Provider-specific detail reaches ssh only through
`ssh_opts` — the same rule as `--ssh-opt`, now written down once per bench
instead of retyped per command.

**Endpoint memory.** A successful `connect` records the resulting endpoint in
`$XDG_STATE_HOME/serialwrap/benches.state.json` (or `SERIALWRAP_STATE_DIR`), which
is what lets later commands say `--bench <code>` with no `--endpoint`. Resolution
order is `--endpoint` > `--socket` > `--bench` > the `config.yaml` fallback. A code
that has not been connected yet returns an explicit error rather than quietly
falling back to your local daemon — the failure mode that would otherwise run a
command against the wrong machine.

`serialwrap benches` lists every configured code with its remembered endpoint and
whether the tunnel is still up:

```json
{"benches":[{"alive":true,"code":"eit-test","endpoint":"tcp://127.0.0.1:7777"}],"ok":true}
```

#### Issuing and enrolling a bench (`tools/`)

Two scripts turn the one-time setup above into two commands. They are
**provider-specific and deliberately live in `tools/`, not in the CLI** — the
`sw_core` surface stays provider-neutral.

```bash
# management side — mint a code: create the tunnel, route DNS, build the bundle,
# write the benches.yaml entry
tools/bench-issue.sh --domain example.com eit-test

# bench side — consume that bundle: install cloudflared, deploy /etc/cloudflared,
# install the service, force key-only sshd, append the controller key, verify
sudo tools/bench-enroll.sh --bundle /path/to/handoff/eit-test
```

`bench-issue.sh` requires a domain (`--domain`, or `BENCH_ISSUE_DOMAIN` /
`SERIALWRAP_BENCH_DOMAIN`) and exits non-zero without one. It emits
`handoff/<code>/` containing the tunnel credentials, a `config.yml` and the
controller's public key — hand that directory to the bench over a channel you
trust, and the bench never needs a browser login or your account-level
`cert.pem`.

`bench-enroll.sh` ends with two checkpoints and fails non-zero if either does
not hold: **CP-1** `Registered tunnel connection` in the cloudflared journal,
**CP-2** a self-ssh through the tunnel succeeds. It touches only its own sshd
drop-in (`sshd_config.d/serialwrap-bench-key-only.conf`) and **reloads** rather
than restarts sshd, so an ssh session running the script does not cut itself
off; it does not modify any existing serialwrap configuration. Both scripts take
`--dry-run` and `--help`.

#### New bench deployment checklist

The material above is organised by concept; this is the same thing as an
operational checklist for "I have a new machine with a UART on it".

**Once per domain — not per bench.** The account-level credential stays on the
management machine and is never handed to a bench.

- [ ] The domain is in your Cloudflare account.
- [ ] `cloudflared tunnel login` has been run once on the management machine, and
      `~/.cloudflared/cert.pem` exists. In the browser you must **select the zone
      and click Authorize**; signing in alone leaves cloudflared printing
      `Waiting for login...` forever and no cert appears.
- [ ] The controller has an ssh keypair for benches
      (e.g. `~/.ssh/id_ed25519_serialwrap_bench`).

**On the new bench, before the scripts run.** None of this is automated — the
enroll script assumes it.

- [ ] Linux with `sshd` running, and outbound 443/TCP plus QUIC/UDP allowed.
- [ ] serialwrap installed and already seeing the UARTs: `serialwrap session list`
      shows the COMs as `READY` locally.
- [ ] The login user is in the group that owns the daemon socket (`dialout` by
      default; the socket is `0660`). If this is wrong the tunnel still comes up
      but readiness stays at `starting`.
- [ ] `sudo` available for the enroll script.
- [ ] **Note the real socket path**: `grep socket_path ~/.config/serialwrap/config.yaml`.
      The issue script defaults to `/run/serialwrap/serialwrapd.sock` (the
      systemd-system location); an `on-demand` bench uses
      `/tmp/serialwrap/serialwrapd.sock` and you must pass `--remote-socket`.
- [ ] **Decide the supervision mode now.** Under `on-demand` there is no systemd
      unit and the socket lives in `/tmp`, so after a reboot the tunnel returns
      but `serialwrapd` does not — the endpoint stays `SOCKET_ERROR` until
      someone starts it by hand. If the bench must recover unattended, install it
      in a systemd supervision mode.

**Three commands.**

- [ ] Management side: `tools/bench-issue.sh --domain <domain> <code>` →
      creates the tunnel, routes DNS, writes `handoff/<code>/`, adds the
      `benches.yaml` entry.
- [ ] Hand `handoff/<code>/` to the bench over a channel you trust (it contains
      that tunnel's credentials).
- [ ] Bench side: `sudo tools/bench-enroll.sh --bundle <dir>` → installs
      cloudflared, deploys `/etc/cloudflared`, installs the service, forces
      key-only sshd, appends the controller key, then verifies **CP-1**
      (`Registered tunnel connection` in the journal) and **CP-2** (self-ssh
      through the tunnel). Non-zero exit if either fails.

**Confirm from the controller.**

- [ ] `serialwrap connect <code>` → `status: active`
- [ ] `serialwrap --bench <code> session list` → the COMs are `READY`
- [ ] `serialwrap --bench <code> cmd submit --selector COM0 --cmd "uname -a" --source agent:me`
      → `status: done` with real UART output

**One trap worth repeating.** If this bench already runs a Named Tunnel, never
run a bare `cloudflared tunnel --url …` on it: it inherits
`/etc/cloudflared/config.yml` and becomes a second connector for your production
tunnel, splitting that hostname's traffic. Use `--config` with an empty file, as
in Route A above.

#### Tunnel management

```bash
serialwrap remote                   # list all current tunnels (status)
serialwrap remote close 7777        # tear down a single tunnel
serialwrap remote close all         # tear down everything
serialwrap remote stop 7777         # same as close
serialwrap remote stop              # stop all tunnels
```

#### `--remote-socket` hardening (recommended for shared relays)

By default `-R` opens a `127.0.0.1:<port>` TCP loopback bind on the peer; if
the relay is a **multi-tenant shared host**, other local users could in
principle still reach that loopback port. Adding `--remote-socket
/path/to.sock` instead creates a **unix socket** on the peer, gated by file
permissions (extending the local daemon socket's 0660 semantics to the
relay). In the **relay** shapes, `-R` and `-L` are two ends of one hop and must
point at the same path — this pairing requirement does **not** apply to topology 2
above, where `-L` alone targets the UART host's own daemon socket and there is no
`-R` to pair with:

```bash
# UART host (-R)
serialwrap remote --remote-socket /tmp/sw-relay.sock tester@RELAY:7777
# agent host (-L, paired)
serialwrap remote -L --remote-socket /tmp/sw-relay.sock tester@RELAY:7777
```

#### Security and trust boundary

- The tunnel gives the peer **full control over the DUT**
  (`command.submit`, `file.push`, `daemon.stop` are all reachable; the
  daemon adds no token auth — trust is delegated entirely to ssh). **Use
  only single-tenant / trusted relays**; shared relays must pair with
  `--remote-socket` above.
- In `-R` tcp-loopback mode (without `--remote-socket`), readiness reuses
  the ssh master connection to run `ss` on the peer and verify the remote
  bind is **loopback only**; if it can't be verified, the check fails, or a
  non-loopback bind is detected (e.g. the peer's sshd has `GatewayPorts`
  exposing the port to `0.0.0.0`), it **fails closed** and returns
  `REMOTE_BIND_UNVERIFIED`, tearing down the already-spawned ssh process so
  no unverified, exposed tunnel is left behind.

#### Limitations and caveats

- **`BatchMode=yes` is forced and cannot be overridden.** The readiness/safety
  defaults are emitted *before* your `--ssh-opt` values and OpenSSH honours the
  first occurrence of a given key, so `BatchMode`, `ExitOnForwardFailure` and the
  `ControlPath` settings are authoritative by design. Consequence: **no
  interactive authentication of any kind**. Authentication must already be
  non-interactive when the tunnel is opened — with a reachability provider whose
  credentials expire (Cloudflare Access tokens, for instance), an expired token
  makes ssh fail immediately with no useful diagnostic, so unattended use needs a
  service token or a refresh performed beforehand.
- `daemon start` does **not support** `--endpoint` (the daemon can only be
  started locally; it returns `REMOTE_NOT_SUPPORTED`).
- **`file.push` / `file.pull`'s `local_path` is a path on the daemon side
  (UART host)**, not on the agent's local machine; to transfer a local file,
  first scp/rsync it to the UART host, then have the daemon do the file
  transfer. WAL and mirror-log paths returned by the RPC are likewise
  UART-host paths.
- **Native Windows supports `serialwrap remote -R/-L`, `connect`, and
  `benches`**. Windows uses process-tree shutdown and does not use OpenSSH
  ControlMaster. Run `serialwrap remote stop [port|all]` to stop one or all
  tunnels; omitting the selector stops all tunnels.
- **OD-12 trust boundary**: a remote tunnel grants full DUT control to users
  authenticated by SSH. Use a single-user workstation and a trusted relay; this
  does not provide same-user isolation on a shared machine.
- For an isolated two-container check, run `./tools/docker/remote_smoke.sh`
  directly; the full flow is documented in
  [`func-test/README.md`](./func-test/README.md) under the **Remote Support
  Docker test flow**.

#### Manual `ssh -R` / `-L` equivalent (without `serialwrap remote`)

If you'd rather not use the convenience layer, you can still run ssh by hand
(this is exactly what `serialwrap remote` generates internally):

```bash
# -R equivalent (expose, run on the UART host; no socat needed — ssh -R
# forwards straight to a local unix socket)
# the socket path is <run-dir>/serialwrapd.sock (RUN_DIR defaults to
# $XDG_RUNTIME_DIR/serialwrap; override with SERIALWRAP_SOCKET)
ssh -N -R 127.0.0.1:7777:"$XDG_RUNTIME_DIR/serialwrap/serialwrapd.sock" tester@AGENT_OR_RELAY

# -L equivalent (connect, relay scenario, run on the agent host)
ssh -N -L 127.0.0.1:7777:127.0.0.1:7777 tester@RELAY

# agent side unchanged
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

Native Windows (daemon listens on TCP loopback `48700`) manual reverse
tunnel:

```powershell
ssh -N -R 7777:127.0.0.1:48700 user@AGENT_OR_RELAY
```

#### Docker smoke test

To quickly verify the current repo's remote-support works across
containers, run:

```bash
./tools/docker/remote_smoke.sh
```

This script:

1. builds `serialwrap:remote-smoke`
2. creates an isolated bridge network (no fixed IP, no MAC pinning)
3. starts a remote daemon container (fake target + `serialwrapd` + `socat`)
4. starts a client container and verifies `daemon status` / `session list` /
   `cmd submit` / `cmd status`

### Event Trigger Engine

The event trigger engine watches UART RX lines and spawns bounded handler
processes when rules match:

```bash
serialwrap event add --file rule.json
serialwrap event list --selector COM0
serialwrap event enable --selector COM0
serialwrap event status --selector COM0
serialwrap event tail --rule-id ops.kernel-panic -n 20
```

Handlers must finish within `timeout_ms`, avoid daemonizing, read the JSON
payload from stdin, and use exit code `0` for success.
On Windows (Rust daemon) handlers run under a Job Object with `cmd.exe /d /s /c`
for `shell` rules; see "Windows handler 語意" in `docs/design-event-trigger.md`.

### Testing

```bash
python3 -m pytest -q tests/
```

`pytest` is the policy reference because it loads the environment isolation and
live-daemon guard in `tests/conftest.py`. `unittest` is still available for
focused debugging:

```bash
python3 -m unittest discover -s tests -v
```

### Rust CLI Build, Bundle, and Lifecycle (Stage 1B)

Stage 1B implements native Rust CLI handling for all 20 CLI groups (`DELEGATED_GROUPS` is empty), native daemon lifecycle, supervision modes, and atomic update/rollback:

- **Native CLI groups (20)**: `device`, `session` (including `console-attach` / `console-detach`), `alias`, `cmd`, `stream`, `log`, `file`, `wal`, `mcu`, `event`, `profile`, `skill`, `remote`, `daemon`, `connect`, `benches`, `supervision-mode`, `service`, `setup`, `doctor`. All 20 groups operate natively without delegation.

#### Build and Bundle

```bash
# Build Rust workspace
cargo build --workspace

# Create development bundle under target/mkbundle-dev
./scripts/rust/mkbundle.sh --dev
```

#### First Installation

```powershell
# Windows Task supervision setup (user session, no admin privilege required)
serialwrap setup --windows-task

# Optional com0com driver setup (requires administrator elevation, SC-36, OD-15)
serialwrap setup --with-com0com
```

#### Lifecycle and Supervision Management

- **Lifecycle Control**: `daemon restart` provides two-reader-safe daemon recycling (stops the old daemon gracefully, waits up to 10 seconds for process exit and device handle release, and launches the new instance).
- **Supervision Management**: `supervision-mode set <MODE>` switches active supervision between `on-demand`, `systemd-user`, `systemd-system`, `windows-task`, and `windows-service` (on Windows, `windows-service` outputs `pending_sudo` instructions for operator execution). Switching performs fail-closed safety preflight and atomic handoff (`daemon.handoff_stop`): active flashing, file transfers, in-flight commands, active leases, or unconfirmed probes refuse the switch; `--force` does not override this safety guard (records `force_ignored: true`).
- **Windows Task Supervision**: `windows-task` operates via Windows Task Scheduler (`schtasks`) with `ExecutionTimeLimit=PT0S`, enabling detached daemon persistence across user sessions with automatic start on user login and restart on failure. `daemon stop` disables the task while stopping and re-enables it afterwards; if the stop is interrupted midway (Ctrl-C, closed window) the task stays disabled, so `daemon start` / `service start` re-enable it before `schtasks /Run` only when neither the supervision-switch hold (`autostart-hold.json`) nor an update/rollback journal (`install-journal.json`) exists. Under either hold, start skips `/ENABLE`, preserves the existing `/Run` response and exit code, and prints a hold explanation to stderr (#276). Start waits up to 5 seconds for the install lock and 15 seconds for the autostart lock. A lock timeout returns exit code 2 and `TIMEOUT` (or the lock's error code) with the original `message`: install-lock failure keeps `phase=install_lock`, while autostart-lock failure keeps `phase=update_autostart_hold` and `reason=autostart_lock_timeout`. Neither response uses `hint` or invokes `/Run`. After acquiring both locks, start reloads `config.yaml`; if the mode is no longer `windows-task`, it releases the lifecycle locks and dispatches the original command once under the new mode. An on-demand `daemon start` continues through the regular daemon-start path. The hold check and `/ENABLE` / `/Run` run under the existing `.install.lock` and `autostart.lock` used by lifecycle transactions. A `supervision-mode set` involving `windows-task` also takes the install lock and can return `TIMEOUT` with `phase=install_lock`. Before setup recovers a switch hold involving `windows-task`, it also takes the existing install transaction lock, even when the hold exists before `.install.lock` has been created.
- **Rollback and Recovery**: `setup --rollback` atomically restores the previous bundle version, CLI binary, Python daemon runtime, and supervisor definitions using `install-journal.json`. The first install that replaces a pipx 0.3.2 install has no previous bundle, so `setup --rollback` cannot return to that pipx install: it returns `INVALID_ARGS` (`rollback_unavailable`) and does not change the installation. A manual return to 0.3.2 is not a supported downgrade.
- **Upgrading from 0.3.x with the daemon running (OD-48, SC-39)**: a 0.3.x daemon does not support `daemon.handoff_stop`. When `setup` positively identifies it (version below 0.4.0, a pipx Python daemon process outside the bundle `versions/` directory), it refuses while flashing or busy, otherwise records the old process in `install-journal.legacy.json` and stops it with its own supervisor (`systemctl stop` when it is the unit's MainPID, else RPC `daemon.stop`; never a hard kill). It switches only after the old process tree has exited and no process of the same user holds the UART for 5 consecutive seconds (up to 330 s), then starts the new daemon. Same-user processes that cannot be inspected at all (their `/proc/<pid>/fd` is unreadable, or every fd entry is denied — on hosts with a systemd user session these are `(sd-pam)` and `systemd --user`) do not block the switch when every other same-user process is clear, provided they already existed when the stop was sent (matched by pid and start time), whether or not all four of their uids (real, effective, saved, fs) are yours — a resident setuid `fusermount3` is admitted too; they are listed in `legacy_stop.uninspectable_procs` (pid, start_ticks, comm, reason, plus `uid_match` — `all`, `partial` such as a setuid tool, or `unknown` — and `uids`) with `holders_status: "partial"`. An uninspectable process that appears after the stop (for example a non-dumpable `ssh-agent` or a setuid UART tool), whatever its uids, a failed pre-stop snapshot (then no uninspectable process is admitted), and any other scan failure still wait until the limit; a process exiting during the scan or the device being unplugged while waiting does not count as a failure. Known trade-off: a setuid tool that was already running before the stop and opens the UART during the wait is not caught. The timeout response reports the last poll's `holders_status`, `uninspectable_procs`, `before_stop_snapshot`, `daemon_scan`, and `last_unstable` (when and why the stability window last broke). 0.4.0 itself waits the full 330 s on such hosts; stop the 0.3.x daemon first when upgrading to 0.4.0. If a later step fails, the install is restored but the old daemon is **not** restarted; the response carries `legacy_daemon_stopped`, `restored`, and `restart_hint`. Pass your current supervision mode explicitly (`--user`, `--system --with-sudo`, `--on-demand`); without a flag `setup` picks one automatically exactly like 0.3.2.

#### First-install and Update Error Handling

| Phase | Common Error Codes | Operator Guidance |
|---|---|---|
| `update_safety_check` | `SESSION_BUSY`, `FLASHING_BUSY` | Flashing, file transfer, or command in flight; wait for completion before retrying (`--force` does not override) |
| `update_confirm_released` | `TIMEOUT`, `DEVICE_STILL_HELD` | Old daemon did not terminate within 10 s or device held; verify process exit and retry (no switch made) |
| `install_lock` | `TIMEOUT` | Response includes `phase=install_lock` and the lock message; verify concurrent operations |
| `update_verify` / `rollback_verify` | `CHECKSUM_VERIFY_FAILED` | Bundle SHA256 or manifest mismatch; re-acquire or rebuild bundle |
| `update_start_and_verify` | `DAEMON_EXITED`, `DAEMON_NOT_READY` | New daemon failed health verification; automatically reverted to previous version |
| `update_autostart_hold` | `INTERNAL_ERROR`, `NEEDS_SUDO`, `TIMEOUT` | Failed to hold supervisor autostart; for a lock timeout, response includes `reason=autostart_lock_timeout` and the message; check permissions or concurrent operations |
| `revert_pending` / `install_recover` | `SESSION_BUSY`, `TIMEOUT` | Daemon handoff refused during recovery; wait for idle and run `setup` again |

#### Deployment and Verification References

- [Agent Permission Model](docs/rust-refactor/deploy/agent-permission-model.md)
- [Windows Installation, Update, and Rollback Guide](docs/rust-refactor/deploy/windows-install-update-rollback.md)
- [Agent Permission Verifier Tool](scripts/rust/verify_agent_perms.py)

#### A/B Blackbox Verification

```bash
# Linux A/B differential verification against Python baseline
./scripts/rust/ab_blackbox.sh --profile debug

# Windows native blackbox verification via PowerShell / WSL interop
./scripts/rust/win-blackbox.sh
```

### Isolated test-device allowlist (OD-11 / SC-19)

For isolated test instances only (throwaway daemon, com0com or other virtual COM pairs). The allowlist makes the daemon discover and select an explicit list of device names; it does not bypass the per-UART exclusive lock (BC-04), does not change the serial backend, and never bypasses Tier-2 exclusivity or handoff.

- Enable with `SERIALWRAP_TEST_DEVICE_ALLOWLIST=COM7,COM8` (comma-separated, matched exactly against `DeviceInfo.by_id`), or with `windows.test_device_allowlist: [COM7, COM8]` in `config.yaml`. The environment variable takes precedence over config.
- It is accepted only when `SERIALWRAP_STATE_DIR`, `SERIALWRAP_RUN_DIR` and `SERIALWRAP_CONFIG_DIR` are all set explicitly and none of them equals its default path. Otherwise the daemon refuses to start: `serialwrapd: TEST_DEVICE_ALLOWLIST_REJECTED: <reason>` on stderr, exit 2, before any state, run or lock file is created. A `windows.test_device_allowlist` that is not a list of strings is refused the same way. If `config.yaml` exists but cannot be read or parsed and the allowlist is not set through the environment, an isolated instance is refused too (`invalid config.yaml: <exception class>`); a non-isolated instance keeps its previous behaviour.
- While the allowlist is active, `serialwrap daemon status` shows `test_device_allowlist: {"enabled": true, "coms": [...], "source": "env"|"config"}`. While it is inactive the key is absent.

### Real-hardware stability suite (#122)

After deploying a new build to this machine (a system with a production daemon
and two real boards), run the manual, unattended real-hardware stability suite.
It drives the installed `serialwrap` CLI against the live daemon and real boards
(post-deployment acceptance) — it does not import `sw_core`, is not collected by
`pytest`, is not run in CI, and is not packaged into the wheel.

```bash
python3 -m realhw --tier p0,p1                    # P0 smoke (×8) + P1 core stability (×20)
python3 -m realhw --tier remote                   # remote tunnel real-hw family (×7, needs docker)
python3 -m realhw --tier longrun --duration 48h   # unattended long run (default 32h when omitted)
```

Reports land in `~/b-log/realhw-reports/<ts>/`. See
[`docs/func-test/realhw-stability-checklist.md`](./docs/func-test/realhw-stability-checklist.md)
for the per-case checklist and the P2 manual procedures.

### TestPilot regression suite (#155)

Bugs that only reproduced on real hardware are locked in as a TestPilot plugin
(`serialwrap_regression`, under `regression/`): 10 scenario families mapped to
closed issues, minutes-scale, meant to run often (after changes / before
releases). Unlike the stability suite above (soak / disruption), it asks one
question — *did anything we already fixed break again?* Every case pins the
deployed CLI path and preflight refuses to run on client↔daemon version skew
(#154 guard).

```bash
# one-off: install the plugin into the TestPilot venv (editable, dev-only)
~/.local/share/testpilot/.venv/bin/pip install -e regression/

testpilot list-plugins                                        # serialwrap_regression appears
testpilot run serialwrap_regression                           # non-destructive families
testpilot run serialwrap_regression --case f3-fail-error-code # single case
```

Destructive families (F9 boot/U-Boot — reboots boards; F10 credential
isolation — temporary device handoff) are gated: create
`regression/serialwrap_regression/testbed.yaml` with `allow_destructive: true`
to include them (they record SKIP otherwise). Reports land in
`~/b-log/regression-reports/tp-<ts>/`. Case↔issue mapping and the "add a case
for a newly fixed bug" SOP:
[`docs/regression-plugin.md`](./docs/regression-plugin.md).

<a id="rust-refactor-benefits-en"></a>

### Rust refactor: baseline comparison and benefits (0.5.0)

This section shows the before/after benefits of the Rust refactor using only data already committed to the repository; no new measurements were taken. The parentheses after a number give its source (a path relative to the repository root, plus the field); "computed" marks a value derived from fields of the same source, and "inference" marks something that is not a measurement. The numbers fall into three categories:

- **Python 0.4.1 vs Rust 0.5.0**: long-run latency, throughput, errors, stuck time, and RSS ("Long-run conditions" through "Resources: RSS"). The candidate is 0.5.0-rc.1; its judgment files record `run.daemon_version` as `0.5.0`. Each platform ran once (n=1), with no rerun.
- **Python development tree vs Rust**: the WAL microbenchmark, event latency, and CLI round trip. For the WAL microbenchmark and event latency, the Python side is a refactor development tree from 2026-10-29 (VERSION still 0.3.2, not an ancestor of v0.4.0 or v0.4.1) that already contains BC-01. The `sw_core/wal.py` used by the WAL microbenchmark is the same blob as in v0.4.1, but the Python daemon used for event latency is not identical to v0.4.1. The CLI round trip compares the Python CLI and the Rust CLI from the same source version. The Rust side is not the 0.5.0 release either.
- **Qualitative only**: the choice of baseline, DF backports, contracts, tests and the L1 lock, the evolution of Windows support, and costs. None of these has before/after numbers measured the same way.

Short names used below:

| Short name | Path |
|---|---|
| Linux baseline judgment | `evidence/stage0/baseline/linux/release-gate.json` |
| Linux candidate judgment | `evidence/stage2/longrun/linux/release-gate.json` |
| Windows baseline judgment | `evidence/stage0/baseline/windows/release-gate.json` |
| Windows official judgment | `evidence/stage2/longrun/windows/release-gate.json` |
| OD-110 judgment | `evidence/stage2/longrun/windows/od110/release-gate-od110.json` |
| Linux latency file | `evidence/stage2/longrun/linux/latency/latency-linux.json` (method: `evidence/stage2/longrun/linux/latency/METHOD.md`) |
| Windows latency file | `evidence/stage2/longrun/windows/latency/latency-windows.json` (method: `evidence/stage2/longrun/windows/latency/METHOD.md`) |

#### What is compared, and why the baseline is 0.4.1

- Only one pair can be compared strictly: the Python daemon 0.4.1 baseline against the Rust daemon 0.5.0-rc.1 candidate, on the same `lr-mixed` engine, the same load, and the same real hardware, 24 h each on Linux and on Windows (`evidence/stage2/longrun/README.md`; `mode` and `run.daemon_version` in the four judgment files).
- This pair only measures "the daemon changed language":
  - 0.4.1 is already a Rust CLI plus the Python daemon (the version table in `docs/rust-refactor/plans/00-master-plan.md`). The baseline judgments' `run.cli_identity` and `run.deployed_content.daemon_live` also show that the CLI under test is `bin/serialwrap` in the version directory and the daemon is the Python interpreter in that version directory's `py/`.
  - 0.4.1 also already contains the Stage 0 Python fixes: 19 DFs were backported to Python and released (see "Benefits of the refactoring process").
  - The benefits of the Stage 1 CLI rewrite and of the Stage 0 fixes are therefore already inside the baseline, so these numbers **underestimate** the overall benefit of the refactor (inference).
- Why the baseline is 0.4.1:
  - OD-10 item 2 (translated): "Stage 0 runs only the **fixed** Python 48h baseline (once per platform); the pre-fix state is referenced through the existing 32h historical data, and BC-01 performance is verified with microbenchmarks and short tests" (OD-10 in `docs/rust-refactor/owner-decisions-2026-10-15.md`). The duration was later changed to 24 h per platform by OD-94 (`workload.min_continuous_duration_s` is 86400 in `realhw/acceptance/longrun_acceptance.yaml`; the OD-94 entry under [0.5.0] in `CHANGELOG.md`).
  - OD-102: the OD-102 entry itself is not in the repository, so this relies on repository documents that cite it. The long-run section of `realhw/acceptance/README.md` says the rounds run staggered per OD-102/OD-103, starting with the Windows Python 0.4.1 baseline (COM6) and then the Linux Python baseline; the opening paragraph of `evidence/stage2/longrun/README.md` describes the candidate long runs as required by OD-102 and states that both platforms are compared with the Python 0.4.1 24-hour baseline of the same platform. 0.4.1 is a released maintenance version (the version table in `docs/rust-refactor/plans/00-master-plan.md`).
- 0.3.2 is used only in the OD-91 MCU flashing simulation A/B: tag `v0.3.2`, origin/main, and the Rust daemon run the existing flash, MCU RPC, handoff, and busy-guard cases, compared node by node, and every difference must be attributed to a source (the OD-91 entry under [0.5.0] in `CHANGELOG.md`; `tests/contract_blackbox/mcu_flash_parity.py`). The A/B result report is not in the repository.
- A long run with 0.3.2 as the baseline, quantifying the overall benefit of Stage 0 through Stage 2, is scheduled after Stage 3; there is no such data yet.
- The old 32h long run ([32h long-run stability summary](#longrun-32h-history), Traditional Chinese section) is historical reference only:
  - It tested v0.0.1-era code: the summary was written in commit 945a905e, and `git describe --tags` gives `v0.0.1-2-g945a905e`.
  - Its controller restarted serialwrap automatically whenever a session was unhealthy (31 run segments, 30 daemon restarts). The current long run preserves the failure state and never restarts automatically: `checks[id=fault_retention_attested].detail.auto_restart_disabled` is true in all four judgment files, and the engine only stops the load on a major event (module docstring of `realhw/cases/longrun.py`).
  - The `lr-mixed` engine was only added on 2026-07-20 (commit 4b4c9c0b, first in v0.2.4). The engine, board count, automatic restarts, and counting definitions all differ, and the spec classifies that run as historical diagnostic evidence (§15.11.5 of `docs/rust-refactor/serialwrap-rust-spec-final.md`), so it cannot be compared side by side with the numbers in this section.

#### Long-run conditions

- Load `lr-mixed` (`realhw/cases/longrun.py`): 4 agent workers send commands to the boards in turn; rounds that are multiples of 10 do an interactive open/close, the other multiples of 3 a background echo, and all remaining rounds a line `submit_and_wait`; each round is followed by a sleep of `uniform(0.5, 2.0)` s. 1 human thread types a line on COM0 every 2–5 minutes. A snapshot is taken every 300 s and an observer sample every 10 s (`workload` in `realhw/acceptance/longrun_acceptance.yaml`).
- Both versions ran the same engine and load contract: `run.engine_files_sha256`, `run.cases_yaml_sha256`, and `acceptance.workload_contract_sha256` are identical in all five judgment files. The threshold-file revision differs: the baselines were judged with `2026-11-20.1` and the candidates with `2026-11-21.1`, frozen by OD-109 (`acceptance.revision` in the judgment files; OD-109 in `docs/rust-refactor/owner-decisions-addenda.md`).
- Frozen thresholds (`thresholds` in `realhw/acceptance/longrun_acceptance.yaml`): unexpected error rate ≤ 0.01 and not higher than the baseline; completions per hour ≥ 0.95 × baseline; RSS limits Linux peak 40390 / steady 40325 kB and Windows 48005 / 38585 kB, slope 256 kB/h; comparison tolerances of 0.002 for the error rate, 0.02 for the throughput ratio, and 300 s for stuck time.

| Platform | Hardware | Baseline 0.4.1 | Candidate 0.5.0-rc.1 |
|---|---|---|---|
| Linux | Two BRCM boards (COM0, COM1); the human only on COM0 | from 2026-11-20T10:27:05Z, 86403 s | from 2026-11-21T10:52:40Z, 86402 s |
| Windows | One Orange Pi 3 board (physical COM6, selector COM0), shared by 4 workers | from 2026-11-20T00:10:53Z, 86402 s | from 2026-11-21T10:49:33Z; the engine stopped itself at 68125 s with `both_boards_stuck`; the OD-110 effective segment ends at 2026-11-22T05:29:16Z (18.66 h) |

(`run.started_at_utc`, `run.duration_s`, and the `counts` keys in the judgment files; `evidence/stage2/longrun/README.md`; `cutoff` in `evidence/stage2/longrun/windows/od110/truncation-receipt.json`)

- **The official judgment of the Windows candidate is FAIL.** At 2026-11-22T05:29:17Z Windows re-enumerated COM6, the session stayed in DETACHED with `last_error` `ATTACH_FAILED:FileNotFoundError`, and every later agent command returned `SESSION_NOT_READY` (`evidence/stage2/longrun/windows/od110/detached-session-list.json`). Under OD-110 the owner excluded the disturbed interval, accepted the valid 18.66 h, and ruled out a rerun (OD-110 in `docs/rust-refactor/owner-decisions-addenda.md`). The OD-110 recalculated judgment itself still has `release_gate_result` FAIL (18 PASS, 2 FAIL, 5 INSUFFICIENT_EVIDENCE; `checks[].result` in the OD-110 judgment); under OD-110 the owner waived `engine_verdict`, `continuous_duration`, `worker_liveness`, `observation_gaps`, `safety_double_holder`, `resources`, and `error_rate_relative` (OD-110 in `docs/rust-refactor/owner-decisions-addenda.md`; `evidence/stage2/longrun/README.md`). There is therefore **no complete 24 h Windows Rust evidence** yet; everything below compares "baseline, full 24 h → candidate, effective segment" on Windows.
- Not retrying a failed attach automatically is a limitation shared by 0.4.1 and 0.5.0 (in `contracts/session_last_errors.yaml`, `auto_reprobe` for `ATTACH_FAILED:*` is false for both `attached` and `detached`; `evidence/stage2/longrun/README.md`) and is listed as 0.5.0 known issue #300. 0.4.1 was not tested in the same situation.
- The runbook in `realhw/acceptance/README.md` says all four rounds run on the Orange Pi 3; the actual Linux hardware follows the COM0/COM1 keys of `counts` in the judgment files and `evidence/stage2/longrun/README.md`: two BRCM boards.
- The two platforms cannot be compared with each other: on Windows the 4 workers share one board lock, estimated to be busy about 96% of the time, and line p50 is about 3.2 s; on Linux it is about 1.7 s. Memory is also measured differently (see "Resources: RSS").

#### Performance: latency and throughput

Line latency has a floor set by the harness: `submit_and_wait` waits a fixed 1.5 s after submitting and then polls `cmd status` every 0.5 s (`settle_s` and `poll_s` in `realhw/drivers.py`), so the minimum is about 1.5 s with 0.5 s steps, and it measures when the harness sees the result, not how long the daemon took. Background results are polled every 1 s (`BG_POLL_INTERVAL_S` in `realhw/cases/longrun.py`), so `bg_result` has about 1 s resolution. The submit event is written before the board lock is taken, so latency includes waiting for the lock. Only interactive and background submit→accepted are free of the polling floor. Percentiles are nearest-rank over successfully completed commands only, in seconds, written as "baseline → candidate".

**Linux** (`runs.<run>.latency['*|<mode>'].<metric>` in the Linux latency file)

| mode: metric | n | p50 | p90 | p99 | p99.9 | max |
|---|---|---|---|---|---|---|
| line: `submit_to_done_s` | 76201 → 76441 | 1.711 → 1.699 | 3.212 → 3.194 | 4.401 → 4.340 | 8.201 → 5.073 | 14.058 → 13.018 |
| interactive: `submit_to_done_s` | 10303 → 10864 | 0.112 → 0.163 | 1.694 → 1.605 | 2.836 → 2.774 | 3.469 → 3.748 | 10.533 → 10.782 |
| background: `submit_to_accepted_s` | 38106 → 38225 | 0.009 → 0.004 | 1.434 → 1.440 | 2.627 → 2.601 | 3.638 → 3.277 | 11.397 → 9.204 |
| background: `bg_result_latency_s_field` | 38102 → 38220 | 0.557 → 0.511 | 0.956 → 0.912 | 1.050 → 1.002 | 1.073 → 1.018 | 11.100 → 10.463 |
| background: `submit_to_bg_result_s` | 38102 → 38220 | 0.857 → 0.805 | 2.069 → 2.027 | 3.277 → 3.185 | 4.580 → 4.050 | 12.023 → 10.466 |

- The line and background median differences are within measurement resolution. Line p99.9 went from 8.201 to 5.073 s; line commands over 6 s occur only on COM0, the board with the human, and dropped from 84 to 22 (sum of the two keys of `runs.<run>.line_tail_gt_6s_attribution`, computed).
- Interactive p50 got slower, 0.112 → 0.163 s (minimum 0.0038 → 0.0257 s); the cause cannot be determined from the event files.

**Windows** (`runs.<run>.segments.<segment>.latency['*|<mode>'].<metric>` in the Windows latency file; the baseline uses `full`, 86400.789 s; the candidate uses `effective_od110`, from the start to the cutoff, 67182.824 s)

| mode: metric | n | p50 | p90 | p99 | p99.9 | max |
|---|---|---|---|---|---|---|
| line: `submit_to_done_s` | 51575 → 39701 | 3.228 → 3.288 | 4.924 → 4.992 | 5.715 → 5.777 | 5.987 → 6.022 | 6.305 → 7.232 |
| interactive: `submit_to_done_s` | 4829 → 4773 | 2.076 → 1.897 | 3.681 → 3.534 | 4.256 → 4.298 | 4.558 → 4.442 | 4.691 → 4.828 |
| background: `submit_to_accepted_s` | 25790 → 19853 | 1.961 → 1.998 | 3.590 → 3.630 | 4.190 → 4.244 | 4.367 → 4.382 | 4.712 → 4.697 |
| background: `bg_result_latency_s_field` | 25794 → 19856 | 0.578 → 0.563 | 0.969 → 0.969 | 1.094 → 1.079 | 1.141 → 1.141 | 1.188 → 2.937 |
| background: `submit_to_bg_result_s` | 25790 → 19852 | 2.536 → 2.564 | 4.160 → 4.212 | 4.944 → 4.997 | 5.233 → 5.263 | 5.428 → 5.878 |

- Most of the raw latency is board-lock queueing: the estimated lock busy fraction is 0.9605 → 0.963 (`comparison_effective_vs_baseline.lock_busy_fraction_est`), and the estimated median lock wait is 1.753 → 1.789 s (the `*` key of `segments.<segment>.lock_wait_est_s`). The differences in the table above mainly reflect queueing, not the daemon.
- With queueing removed, the estimated service time (mean; `mean_diff_ms` in `comparison_effective_vs_baseline.service_time_est_s`) is slower on the candidate, as the table below shows. It is the sum of the CLI subprocess, the RPC, and the daemon, and the two CLIs are different builds, so it cannot be attributed to the daemon alone.

| Windows action (estimated service time, mean) | Baseline → candidate (s) | Difference |
|---|---|---|
| line (minus the 1.5 s settle) | 0.0792 → 0.0932 | +14.0 ms |
| interactive open + close | 0.0782 → 0.0903 | +12.1 ms |
| background submit | 0.0395 → 0.0466 | +7.1 ms |

- WAL breakdown (`comparison_effective_vs_baseline.wal_decomposition_s`): the median from the estimated lock acquisition to the WAL TX record is 0.0456 → 0.0457 s, from WAL TX to the returning prompt 0.0231 → 0.0235 s, and for human input from WAL TX to the output-line RX 0.0125 → 0.0131 s.
- The line maximum of 7.232 s falls around an unexplained RX stall in the candidate (the largest gap between adjacent WAL records in the effective segment is 4.261 s, `segments.effective_od110.wal.largest_gaps_wall_s`); the cause cannot be determined from the evidence files.
- Each run had one backward step of the system wall clock (baseline −1.541 s, candidate −1.493 s, `runs.<run>.clock_steps_observer`). Pairs that span the step are left out of latency and service time (the service-time chain excludes 15 in the baseline and 14 in the candidate effective segment, `segments.<segment>.service_chain_excluded`); completion and error counts are not affected.

**Throughput** (closed-loop load)

| Platform | Completions per hour | Change | Per-worker ratio (judgment file, threshold ≥ 0.95) |
|---|---|---|---|
| Linux | 5191.7 → 5230.1 | +0.74% | 1.0022–1.0161, all 8 keys PASS |
| Windows | 3425.344 → 3447.667 | +0.652% (submissions per hour −0.997%) | 0.9909–0.9960, all 4 keys PASS |

(Linux: `runs.<run>.throughput['*'].completed_per_h` in the Linux latency file, and `checks[id=throughput_relative]` in the Linux candidate judgment. Windows: `comparison_effective_vs_baseline.throughput['*']` in the Windows latency file, whose denominator is the wall length of the segment, 18.6619 h for the candidate; `checks[id=throughput_relative]` in the OD-110 judgment, whose denominator is the engine's 68125 s including the excluded DETACHED interval, so its ratios are lower; the Windows official judgment, which removes the non-READY interval, gives 1.0046–1.0098)

- Throughput is closed-loop: each worker waits for its previous action to finish before sending the next, line has an extra 1.5 s settle, and each round is followed by a random 0.5–2.0 s sleep. Completion counts can only show "not slower"; they are not a capacity measurement. The change on both platforms is within the 0.02 throughput tolerance, so the conclusion is **not worse than the baseline**.
- Windows by mode: line and background completions per hour are 0.98998 and 0.98999 × the baseline, and only interactive is 1.27141 × (`comparison_effective_vs_baseline.throughput_by_mode`). Interactive went up because the share rejected with `SESSION_BUSY` fell from 22.589% to 0.317% (`comparison_effective_vs_baseline.interactive_session_busy_share`). The higher Linux completion count also matches fewer interactive `SESSION_BUSY` rejects (699 → 136, see "Stability"; inference). So neither +0.652% nor +0.74% can be read as "faster overall".

#### Stability

| Item | Linux: baseline → candidate | Windows: baseline → candidate effective segment |
|---|---|---|
| Unexpected errors | 19 → 10, all on COM0 | 0 → 2 |
| Unexpected error rate | 1.5246e-04 → 7.966e-05 | 0 → 3.108e-05 (the OD-110 judgment says 6.2e-05; see below) |
| Error types | baseline: FLUSHED_BY_RECOVERY 15, reported done but no marker in stdout 4; candidate: FLUSHED_BY_RECOVERY 9, reported done but no marker in stdout 1 | candidate: 2, both line, reported done but no marker in stdout |
| Expected rejects (not errors) | 2398 → 1876: `busy` 1699 → 1740, interactive `SESSION_BUSY` 699 → 136 | 3768 → 1843: `busy` 1826 → 1822, interactive `SESSION_BUSY` 1942 → 21 |
| unresolved / bg_lost | 0 / 0 → 0 / 0 | 0 / 0 → 2 / 0 (finished after the cutoff; see below) |
| Stuck (continuous non-READY) | 0 s → 0 s on both boards | 0 s → 0 s (the official judgment has an open 929.99–943.72 s segment on COM0) |
| Daemon restarts | `liveness_restart` 0 → 0, pid unchanged throughout | same |
| WAL safety scan | 302287 → 302992 records; `loss_flags`, `unauthorized_tx`, `cross_context_replay`, `dangerous_auto_resend` all empty | 360117 → 276660 records (full run for the candidate); all empty as well |
| Double holder | `safety_double_holder` events 0 → 0 | events 0 → 0; exclusivity probes 288 → 224, all `exclusive`; the candidate check is INSUFFICIENT_EVIDENCE (`detail.reason` is `probe_gap`, COM0 67444.7–67825 s; per `evidence/stage2/longrun/README.md` the gap falls in the excluded interval), waived under OD-110 |
| Judgment | baseline 17 PASS + 8 NOT_APPLICABLE_BASELINE → candidate 25/25 PASS | baseline `baseline_result` PASS → candidate official **FAIL**; the OD-110 recalculation still has `release_gate_result` **FAIL** (18 PASS, 2 FAIL, 5 INSUFFICIENT_EVIDENCE), and its 7 non-PASS checks are waived under OD-110 |

(`counts['*']`, `stuck`, `walscan`, `checks[].result`, `checks[id=liveness_restart]`, `checks[id=safety_double_holder]`, `baseline_result`, and `release_gate_result` in the judgment files, with the Windows candidate column from the OD-110 judgment; error types and reject breakdown from `runs.<run>.unexpected.items` and `runs.<run>.rejects.total` in the Linux latency file, and from `segments.<segment>.unexpected`, `segments.<segment>.rejects.total`, `segments.<segment>.exclusivity_probes`, and `segments.<segment>.observer.daemon_pids` in the Windows latency file)

- Linux is one 24 h run against one 24 h run, and the error-rate difference is far below the 0.002 tolerance, so the conclusion is **not worse than the baseline**; it cannot be written as "errors halved".
- On Windows, 2 commands were submitted before the cutoff and finished after it (one line `done`, one background `bg_result:done`, `segments.effective_od110.cut_by_segment_end`). The gate counts them as unresolved, so the OD-110 judgment's error rate is (2 + 2) ÷ (64340 + 2 + 2) = 6.2e-05; with "completed + unexpected" as the denominator the actual rate is 3.108e-05 (`segments.effective_od110.unexpected.rate_vs_completed_plus_unexpected`). That is higher than the baseline's 0 but within the 0.002 tolerance; the gate still judges `error_rate_relative` INSUFFICIENT_EVIDENCE (`checks[id=error_rate_relative].detail['*'].result` in the OD-110 judgment), and it is waived under OD-110.
- Checked one by one against the WAL, those 2 Windows errors are #294 type B, i.e. a human and an agent operating the same session at once, a 0.5.0 known issue (`evidence/stage2/longrun/README.md`). The same README describes the 1 such error in the Linux candidate as "an agent inserted while a human line was split".
- The full Windows candidate run also has 2860 `SESSION_NOT_READY` (line 1716, background 858, interactive 286), all after 05:29:17Z, which makes the full-run error rate 0.0426 (`counts['*'].error_rate` in the Windows official judgment; `segments.full.unexpected.by_mode_detail` in the Windows latency file).
- In Linux `safety_double_holder`, `holder_unknown_samples` is 8648 on both sides, which equals all observer samples; on Linux this check therefore relies only on multi_open, foreign_holders, and the scan for other serialwrapd processes (`_double_holder_check` in `realhw/acceptance/gate.py`).

#### Resources: RSS

| kB | Linux (VmRSS): baseline → candidate | Windows (WorkingSetSize): baseline → candidate effective segment |
|---|---|---|
| First | 30372 → 14224 | 37064 → 11816 |
| Peak | 32312 → 22428 | 38404 → 35396 |
| Steady (gate definition) | 32260 → 22032 | 30868 → 33906 |
| Last | 32064 → 22128 | 30868 → 34020 |
| Slope (kB/h) | −9.53 → +55.17 | −233.106 → +31.939 |
| Common window [4 h, 18.66 h): median / slope | — | 30802 → 33890 / −22.036 → −32.695 |
| Valid snapshots (288 expected) | 287 → 287 | 287 → 224 |
| Judgment | candidate PASS (limits 40390 / 40325 / 256) | candidate values within the limits 48005 / 38585 / 256, but too few snapshots, so INSUFFICIENT_EVIDENCE, waived under OD-110 |

(`checks[id=resources].detail.calibration` in the Linux baseline judgment and `checks[id=resources].detail.stats` in the Linux candidate judgment, reproduced by `runs.<run>.resources` in the Linux latency file; `segments.<segment>.resources` and `rss_common_window` in the Windows latency file, identical to `checks[id=resources]` in the Windows baseline judgment and the OD-110 judgment)

- The Linux candidate's peak and steady RSS are about 30% lower than the baseline (−30.6% and −31.7%, computed), but the slope turned from negative to positive; +55.17 kB/h is within the 256 limit, and 24 h is not enough to tell whether it levels off.
- The Windows candidate's steady value is 9.8% **higher** than the baseline (computed). The two windows differ in length (24 h vs 18.66 h), and the common window is higher as well (median 30802 → 33890 kB). The baseline's first value is above its steady value: the hourly medians for t in 2–3 h, 3–4 h, and 4–5 h are 38404, 36208, and 30932 kB (keys `2`, `3`, `4` of `segments.full.resources.hourly_median_kb` in the Windows latency file), and only after that is it stable, so its negative slope does not mean a continuing decline.
- Linux measures the daemon process's VmRSS and Windows measures WorkingSetSize (`realhw/procobs.py`); the measures differ, so the two platforms cannot be compared. Neither side has comparable CPU, thread, or fd/handle data.

#### Measurements outside the long run (Python development tree vs Rust)

| Measurement | Python | Rust | Source |
|---|---|---|---|
| WAL append p50 / p99 (ms) | 1.010 / 3.207 | 0.0211–0.0216 / 0.0505–0.0591 | `docs/rust-refactor/reviews/p5-evidence/od61-wal-s1w-wsl2-86b54d8/README.md`; `append_ns` in the JSON files of the same directory |
| WAL rotate maximum pause (ms) | 902.3 | 41.3–55.2 | same, `rotate_max_ns` |
| Event latency, release_request, idle (ms) | max 154.2–156.4 | p99 6.54–7.11 (max 11.84–76.32) | `runs` in `docs/rust-refactor/reviews/p5-evidence/event-latency-od45-python-diagnostic-r7-261029.json` and `docs/rust-refactor/reviews/p5-evidence/event-latency-od45-rust-r7-261029.json` |
| Event latency, release_request, flood 20000 B/s (ms) | max 14.7–28.3 | p99 6.05–8.07 (max 9.62–30.59) | same |
| Event latency, stop_request and command_cancel (ms) | p99 all ≤ 3.42 | p99 all ≤ 1.88 (max ≤ 16.08) | same |
| CLI round trip `daemon status` p50 / p95 (ms) | about 155 / 220 | about 16 / 20 | the CLI performance item in `docs/rust-refactor/release-0.4.0-plan.md` |

- **WAL (OD-61)**: an in-process WalWriter microbenchmark (S1-W: 4 streams × 10,000 records × 1,024 B, rotate at 64 MiB, unthrottled), without the daemon, the serial port, or RPC. WSL2 host (AMD Ryzen 9 9900X, ext4), the same time window on 2026-10-29, one Python run and three Rust runs.
  - The Python side is the 86b54d8 development tree (`git describe --tags` gives `v0.3.2-584-g86b54d8d`; not an ancestor of v0.4.0 or v0.4.1). The JSON's `env.artifacts.cli` says `serialwrap 0.3.2`, but that is only the VERSION string: this tree already contains BC-01 (commit b707ad6e), and its `sw_core/wal.py` is the same blob as in v0.4.1. WAL writing in v0.3.2 was never measured.
  - The rotate pause depends on how much dirty data is pending at fsync time; in an earlier measurement on the same host Python took only 108–132 ms, so the ratio is unstable.
  - Both sides exceed the native thresholds of spec §1.2; Rust passed all three runs under the OD-66 WSL2 thresholds (F200 and F201 in `docs/rust-refactor/reviews/p5-fix-responses.md`).
- **Event latency (OD-45 r7)**: an external "RPC sent → response" measurement on a 4-core Linux host (round 7 in `docs/rust-refactor/reviews/p5-t22-gate-run.md`).
  - Both sides were built from 1b83da9d (`identity.source_commit` in both JSON files). On the Python side, VERSION says 0.3.2 but the tree already contains BC-01; `git describe --tags` gives `v0.3.2-591-g1b83da9d`, it is not an ancestor of v0.4.0 or v0.4.1 (`git merge-base --is-ancestor`), and its `sw_core` plus `serialwrapd.py` differ from v0.4.1 in 16 files (`git diff --shortstat 1b83da9d v0.4.1 -- sw_core serialwrapd.py`), so this Python daemon is not the 0.4.1 baseline. Rust is a P5 build, not 0.5.0.
  - Python ran in diagnostic mode with 50 samples per run (p99 equals max); Rust had 500 samples per run. The two sides are not symmetric.
  - Both verdicts are INSUFFICIENT_EVIDENCE (limits not frozen; `verdict`, `reasons`). Python r6 was also judged FAIL: one idle release_request run had a max of 255.37 ms, above the 250 ms limit (`docs/rust-refactor/reviews/p5-evidence/event-latency-od45-python-diagnostic-r6-261029.json`).
  - Only idle release_request differs by more than an order of magnitude: Python max (n=50, equal to p99) 154.2–156.4 ms against Rust p99 6.54–7.11 ms is about 22–24× (computed); max against max it is still about 2.0–13.2× (computed). Under flood, Python max 14.7–28.3 ms against Rust p99 6.05–8.07 ms is only about 1.8–4.7× (computed), and the Rust max of 9.62–30.59 ms overlaps the Python max, with its highest value of 30.59 ms above Python's 28.3 ms. For stop_request and command_cancel, p99 stays within a few ms on both sides, but the Rust max reaches 16.08 ms (command_cancel, idle, run 1) while the Python max is ≤ 3.42 ms (`runs[].max_ms`).
- **CLI round trip (Stage 1)**: the Rust CLI against the Python CLI from the same source version; both CLIs talked to the same Python daemon, measured on WSL2 under heavy background load, not a standard environment, and Windows was not measured. This is a 0.4.0 benefit already inside the 0.4.1 baseline, so the long-run comparison cannot see it.

#### Benefits of the refactoring process (qualitative only)

- **DF (defect fix) backports**: `contracts/behavior_changes.yaml` (revision 11) registers 27 DFs.
  - 19 were also fixed in Python and released with 0.4.0 and 0.4.1: DF-01–17 and DF-19 (0.4.0) and DF-25 (0.4.1). The basis is that these 19 are IMPLEMENTED in `contracts/behavior_changes.yaml` at the v0.4.1 tag (`changes[].status`, `applies_to.python.min_version`), plus [0.4.0] and [0.4.1] in `CHANGELOG.md`. Of these, 8 are CLI or setup items (the CLI shipped in 0.4.x is already Rust) and 11 are on the daemon side.
  - 7 are fixed only in Rust, with Python keeping the old behavior: DF-20–24, DF-26, and DF-27 (per each item's `compatibility_impact`).
  - The Python fix for DF-18 (`os.rename` changed to `os.replace`) exists only in the v0.5.0 tree and was not released with any Python daemon version.
  - Most of these DFs were found while auditing Python against the final spec (§1.2 "DF: defect and safety fixes (fixed on both sides)" in `docs/rust-refactor/plans/spec-reconciliation.md`), so they are a benefit of the refactoring process and not all a benefit of the Rust language (inference).
  - The current `status` field reads 21 IMPLEMENTED, 6 APPROVED, 0 VERIFIED (only the owner marks VERIFIED), so it cannot be read directly as completion.
- **Test counts** (static counts, parametrization not expanded; `git ls-tree -r --name-only <tag> -- tests crates`, `git grep -c -E '^\s*(async )?def test_' <tag> -- tests`, `git grep -c -E '#\[(tokio::)?test' <tag> -- crates`) are in the table below. A large share of the new pytest tests are gates, contracts, and A/B black-box tests, so product coverage did not grow in the same proportion.

| Test counts | v0.3.2 | v0.4.1 | v0.5.0 |
|---|---|---|---|
| `test_*.py` files / `def test_` under `tests/` | 147 / 1759 | 340 / 4602 | 425 / 5415 |
| `.rs` files / `#[test]` + `#[tokio::test]` under `crates/` | 0 / 0 | 194 / 1116 | 449 / 3721 |

- **Behavior contracts**: v0.3.2 has no `contracts/`; v0.4.1 has 564 files and v0.5.0 has 601 (`git ls-tree -r <tag> -- contracts/`). In v0.5.0, `contracts/error_codes.yaml` defines 100 error codes and `x-methods` in `contracts/rpc_schema.json` lists 55 RPC methods; the registry has 68 entries (BC 5, SC 36, DF 27).
- **L1 required-node lock** (`sets` in `tests/acceptance/l1_required.lock.json`): v0.3.2 has none; v0.4.1 has 10 sets and 5306 unique nodeids; v0.5.0 has 61 sets and 10849 (pytest 7142, cargo 3707).
- **Evolution of Windows support**:
  - v0.3.2: the Python daemon already supported Windows (pyserial serial port, TCP loopback RPC, Telnet console, #84, #131), and releases carried PyInstaller-built `serialwrap.exe` / `serialwrapd.exe` (the `publish-windows-exe` job in `.github/workflows/release.yml` at the v0.3.2 tag).
  - 0.4.1: the Windows zip was first published (OD-78), containing the Rust CLI/launcher plus the Python daemon on a bundled CPython 3.12.3 runtime ([0.4.1] in `CHANGELOG.md`).
  - 0.5.0: the daemon in the zip is now Rust. `run.deployed_content.daemon_live[0].image_path` in the Windows official judgment points to `bin\serialwrapd.exe` in the version directory, while the baseline's points to `py\python.exe`. The Rust daemon provides the Windows TCP/Telnet console and the optional com0com console ([0.5.0] in `CHANGELOG.md`). The Windows rows of the L1 lock, summed over its sets (cross-set duplicates included), grew from 5442 in v0.4.1 to 13070 in v0.5.0; unique Windows nodeids went from 4407 to 6808 (`sets.*.windows.nodeids`). It is also the first Windows 24 h baseline-versus-candidate long run (official FAIL, effective segment accepted under OD-110).

#### Costs and known issues

- **Install artifact size**: the repository has no citable measurement, so no numbers are given here.
- **0.5.0 still ships a Python runtime and still requires `/usr/bin/python3.12`**:
  - Linux: in v0.5.0, `scripts/rust/mkbundle.sh` still creates `py/` with `python3 -m venv --copies` inside `assemble_bundle()`; Stage 2 only changes the manifest's `components.daemon.implementation` to `rust` and `entry` to `bin/serialwrapd`. `install.sh` still checks `/usr/bin/python3.12` (`PYTHON312_DEFAULT` and the requirement check) and exits 2 when it is missing; `install.sh` is identical in v0.5.0 and v0.4.1.
  - Windows: `versions\<version>\py\` in the zip still contains the CPython 3.12.3 embeddable runtime, PyYAML/pyserial, and `sw_core` (header of `scripts/rust/mkbundle-windows.ps1`).
  - Retiring the Python daemon is scheduled for Stage 3 (1.0.0, the version table in `docs/rust-refactor/plans/00-master-plan.md`); 0.5.0 has not yet delivered the benefit of dropping the Python dependency.
- **Code size** (per-file counts of `git grep -c '' <tag> -- ':(glob)sw_core/**/*.py' serialwrapd.py` and `git grep -c '' <tag> -- 'crates/**/*.rs'`, summed, including blank lines and comments; without `:(glob)` the files directly under `sw_core/` are missed) is in the table below. 0.5.0 carries two implementations at once: the Python daemon is still in the source tree and in the bundle (only 2 files changed from v0.4.1 to v0.5.0, i.e. DF-18), and the Rust side is about 267 thousand lines (including tests).

| Lines of code (files) | v0.3.2 | v0.4.1 | v0.5.0 |
|---|---|---|---|
| Python: `sw_core/**/*.py` + `serialwrapd.py` | 19,522 (53) | 29,480 (62) | 29,480 (62) |
| Rust: `crates/**/*.rs` (including tests) | 0 (0) | 92,142 (194) | 267,061 (449) |

- **0.5.0 known issues** (the 0.5.1 fix status is noted inline; "Known issues" in `docs/rust-refactor/stage2-release-install.md`):
  1. Stopping or restarting the daemon during a file push (#282, #296).
  2. In-flight `session self-test`, `session recover`, and interactive operations return `EXCEPTION` at shutdown (#297).
  3. **Fixed in 0.5.1 (#294; includes #262 and #271):** 0.5.0 could let a human prompt or command output ending in `=> ` complete an agent command too early, and it could discard no-newline stdout by cutting at the prompt regex match start. Rust now uses exact echo/tail boundaries and source-verified prompt evidence; no-echo commands without human interleaving can recover from a real line-start profile match even after evidence is cleared, while NUL and known inline stdout are preserved. The 2 unexpected errors of the Windows long-run candidate were the original 0.5.0 behavior.
  4. A USB serial port that drops briefly and comes back is not re-attached automatically (#300; 0.4.x behaves the same). The official FAIL of the Windows long-run candidate comes from this.
  5. Upgrade install: on Linux, `setup` returns `SESSION_BUSY` while an interactive console is connected; on Windows it may return `TIMEOUT` when the daemon is not running, and the safety check does not read `socket_path` from config.yaml; a `__pycache__` left in the bundle directory makes checksum verification fail.
  6. The Windows zip does not include the optional com0com component.
- **Unfavorable or uncertain results** (see the sections above):
  - Long run: Linux interactive p50 0.112 → 0.163 s; the Linux RSS slope turned positive (+55.17 kB/h); Windows unexpected errors 0 → 2 (within the 0.002 tolerance, but the gate's `error_rate_relative` is INSUFFICIENT_EVIDENCE, waived under OD-110); Windows line and background completions per hour are about 1% below the baseline (0.98998 and 0.98999 ×; computed); Windows line max 6.305 → 7.232 s and `bg_result_latency_s_field` max 1.188 → 2.937 s; the estimated Windows service time is 7.1–14.0 ms higher per action; Windows steady RSS is 9.8% higher; there is no complete 24 h Windows Rust evidence, and the OD-110 recalculated judgment is still FAIL and is accepted only through waivers.
  - Outside the long run: under flood the highest Rust event-latency release_request max (30.59 ms) is above the Python max (28.3 ms); the Rust stop_request/command_cancel max reaches 16.08 ms against Python ≤ 3.42 ms.

#### Where the evidence is

| Content | Path |
|---|---|
| 0.4.1 baseline judgments | `evidence/stage0/baseline/linux/release-gate.json`, `evidence/stage0/baseline/windows/release-gate.json` |
| 0.5.0-rc.1 candidate judgments, OD-110 recalculation and notes | `evidence/stage2/longrun/README.md`, `evidence/stage2/longrun/linux/release-gate.json`, `evidence/stage2/longrun/windows/release-gate.json`, `evidence/stage2/longrun/windows/od110/` |
| Recalculated latency, throughput, errors, and RSS (each with METHOD.md, JSON, tools/, SHA256SUMS) | `evidence/stage2/longrun/linux/latency/`, `evidence/stage2/longrun/windows/latency/` |
| Long-run engine, thresholds, and gate | `realhw/cases/longrun.py`, `realhw/drivers.py`, `realhw/procobs.py`, `realhw/acceptance/longrun_acceptance.yaml`, `realhw/acceptance/gate.py`, `realhw/acceptance/README.md` |
| Owner decisions, spec, and version plan | `docs/rust-refactor/owner-decisions-2026-10-15.md` (OD-10), `docs/rust-refactor/owner-decisions-addenda.md` (OD-109, OD-110), `docs/rust-refactor/serialwrap-rust-spec-final.md` (§15.11.5), `docs/rust-refactor/plans/00-master-plan.md` |
| WAL microbenchmark, event latency, CLI round trip | `docs/rust-refactor/reviews/p5-evidence/od61-wal-s1w-wsl2-86b54d8/`, the event-latency-od45 files in `docs/rust-refactor/reviews/p5-evidence/`, `docs/rust-refactor/reviews/p5-t22-gate-run.md`, `docs/rust-refactor/reviews/p5-fix-responses.md`, `docs/rust-refactor/release-0.4.0-plan.md` |
| Contracts, behavior-change registry, L1 lock | `contracts/`, `contracts/behavior_changes.yaml`, `tests/acceptance/l1_required.lock.json` |
| MCU flashing simulation A/B (OD-91) | `tests/contract_blackbox/mcu_flash_parity.py` |
| 0.5.0 known issues and install notes | `docs/rust-refactor/stage2-release-install.md` |
| 32h historical data | [32h long-run stability summary](#longrun-32h-history) (Traditional Chinese section) |

### Further Reading

- Detailed design and API contract: [`docs/serialwrap-spec.md`](./docs/serialwrap-spec.md)
- Heartbeat keepalive design: [`docs/design-heartbeat-keepalive.md`](./docs/design-heartbeat-keepalive.md)
- File transfer design: [`docs/design-file-transfer.md`](./docs/design-file-transfer.md)
- Event trigger design: [`docs/plan-event-trigger.md`](./docs/plan-event-trigger.md)

---

## 繁體中文

![serialwrap 總覽——從 raw TTY 到受控共享的 UART broker，human-in-the-loop 協作與完整的狀態／WAL 可追溯](docs/images/serialwrap-tw.png)

`serialwrap` 是面向單一 UART、多 agent 與多人 console 共用的 broker。主線由 `serialwrapd`、`serialwrap` CLI 與 `minicom_router.sh` 組成，目標是在不污染 target UART 輸入的前提下，保留單寫入仲裁、透明 console 視圖、結果擷取與故障診斷能力。

## 核心特性

- target UART 只接收原始 command 或 raw keystrokes，不注入任何 begin/end marker。
- 同一個 COM 可同時 attach 多個 minicom；所有 console 都看到同樣的原始 RX 內容。
- 所有前景命令透過 arbiter 單寫入排隊，避免 agent/human 交錯寫入。
- 支援 `line`、`background`、`interactive` 三種執行模式。
- 內建 `session self-test`、`session recover`，可區分裝置遺失、TTY 重綁、bridge stale、target 無回應等狀態。
- 保留 `raw.wal.ndjson` 權威記錄，並提供人類可讀的 `raw.mirror.log` 與 `log tail-text`。

## 依賴

- Linux x86_64，glibc >= 2.39（Ubuntu 24.04 以上）
- `/usr/bin/python3.12`：0.5.0 的 `install.sh` 仍會檢查它。實際執行的 daemon 已是 Rust 的 `serialwrapd`，但 bundle 仍內附綁定此直譯器的 Python runtime（`py/`）。Python daemon 退役排在 1.0.0（Stage 3），見 [Rust 重構：基線比較與效益](#rust-refactor-benefits-zh)
- `curl` 或 `wget`：下載 release 用（`--bundle` 離線安裝不需要）
- `pyyaml`：已內附於 bundle，無需另外安裝
- `jq`：`serialwrap-minicom`（由 `minicom_router.sh` 物化而來）解析 session 狀態需要，不要直接 `minicom -D /dev/ttyUSBx`
- `minicom`：human console 路徑需要，一律經 `serialwrap-minicom COMx` 呼叫，不要直接 `minicom -D /dev/ttyUSBx`（會與 daemon 搶 tty，two-reader）
- 以上三項（`serialwrap-minicom`／`jq`／`minicom`）`serialwrap doctor` 皆會檢查是否在 PATH

## 系統方塊圖

[互動式流程架構圖](docs/architecture/architecture.html) — [來源與重建說明](docs/architecture/README.md)。以瀏覽器開啟下載的 HTML 驗收；中央編號是實際呼叫鏈，不是 Cortex workflow。

```mermaid
flowchart LR
    A["Agent"]
    C["CLI"]
    R["Minicom Router"]
    H1["Minicom A"]
    H2["Minicom B"]
    D["serialwrapd"]
    S["Service"]
    Q["Arbiter"]
    SM["SessionMgr"]
    U["UARTBridge"]
    T["Target"]
    W["raw.wal.ndjson"]
    X["raw.mirror.log"]

    A --> C
    C --> D
    R --> D
    H1 --> R
    H2 --> R
    D --> S
    S --> Q
    S --> SM
    Q --> U
    SM --> U
    U --> T
    U --> W
    U --> X
    U --> H1
    U --> H2

    classDef actor fill:#e8f1ff,stroke:#335c99,stroke-width:1px;
    classDef core fill:#eef7e8,stroke:#4f7a3f,stroke-width:1px;
    classDef io fill:#fff4e6,stroke:#9a6b25,stroke-width:1px;

    class A,C,R,H1,H2 actor
    class D,S,Q,SM core
    class U,T,W,X io
```

## 啟動流程圖

```mermaid
sequenceDiagram
    participant CLI as CLI
    participant D as serialwrapd
    participant W as Watcher
    participant SM as SessionMgr
    participant U as UARTBridge
    participant T as Target

    CLI->>D: daemon start
    D->>W: start poll
    W-->>D: devices
    D->>SM: update_devices
    SM->>U: attach by-id
    U->>T: empty line
    T-->>U: prompt / login / boot log
    alt 已有 shell prompt
        U->>T: ready_probe
        T-->>U: nonce + prompt
        U-->>SM: READY
    else 尚未 ready
        U-->>SM: ATTACHED
    end
    D-->>CLI: health ok
```

## Session 狀態機

```mermaid
stateDiagram-v2
    [*] --> DETACHED
    DETACHED --> ATTACHING: device seen
    ATTACHING --> READY: prompt ok
    ATTACHING --> ATTACHED: login needed
    ATTACHING --> ATTACHED: passthrough
    ATTACHING --> DETACHED: device lost
    ATTACHED --> READY: login ok
    ATTACHED --> READY: auto re-probe ok
    ATTACHED --> READY: recover ok
    ATTACHED --> READY: passthrough 靜默 30 秒
    ATTACHED --> DETACHED: detach
    DETACHED --> ATTACHING: auto re-probe
    READY --> ATTACHED: recover fallback
    READY --> DETACHED: unplug
    READY --> RECOVERING: reboot cmd
    RECOVERING --> READY: auto relogin ok
    RECOVERING --> ATTACHED: prompt not ready
    RECOVERING --> DETACHED: device lost
    ATTACHED --> RELEASED: device release
    READY --> RELEASED: device release
    RELEASED --> ATTACHING: device attach
    ATTACHED --> FLASHING: mcu flash（/dev/ttyMCU 認線）
    READY --> FLASHING: mcu flash（/dev/ttyMCU 認線）
    FLASHING --> ATTACHED: flash 結束（恢復先前）
    FLASHING --> READY: flash 結束（恢復先前）
```

### `ATTACHED` vs `READY`：可不可以下命令（command_capable）

`ATTACHED` 代表「裝置已連上、console 可用」，但**不保證能下 line 命令**；`READY` 才代表
broker 能框出命令的輸出（送出 → 看到 prompt → 取回 stdout）。一個 session 能不能進 `READY`
取決於它綁的 profile 是否 **command-capable**：

- **command_capable** = profile 的 `ready_probe` 非空（取代舊的「`platform == passthrough` 就不可用」寫死）。
- 無 `ready_probe` 的非 passthrough profile → 維持 `ATTACHED`；對它 `cmd submit` 會回明確的 **`PROFILE_NOT_COMMAND_CAPABLE`**（附 hint），而非語意不清的 `SESSION_NOT_READY`。
- **`platform=passthrough`（含 `others-template`）一經選定（explicit target、`session pin` 或 sticky）即不 login、不送 `ready_probe`**，即使已設定 `ready_probe` 也一樣（SC-35）。attach 時零 TX 並停在 `ATTACHED`；連續 **30 秒**沒有 RX 即自動升 `READY`。動態偵測（只有在沒有任何 template 匹配時才會選中 passthrough）與 `fallback` session 每次 re-attach 的重新偵測，仍會在 session 建立前由獨立的 PROBE bridge 送出一個 `\n` 探測；要避免，請 pin 該 profile 或使用 explicit target。`ATTACHED` 時 `cmd submit` 回 `SESSION_NOT_READY` 並附 `passthrough_ready_in_s`（剩餘秒數）；`file.push`／`file.pull` 對 passthrough 一律回 `PROFILE_NOT_COMMAND_CAPABLE`。
  命令完成條件依序為 `cmd submit --completion-regex`（console 不送 prompt 時建議每次都帶）、可用的 profile `prompt_regex`；兩者皆未命中（或皆不可用）則回 `PROMPT_TIMEOUT`（`recovery_action: NONE`），不送 Ctrl-C／Ctrl-D，session 維持 `READY`；擷取到的輸出以 `command.result_tail`（`serialwrap cmd result-tail --cmd-id`）讀回。
- 有 `ready_probe`（+ 能匹配目標 prompt 的 `prompt_regex`）→ 走正常 probe 進 `READY`，`cmd submit` 可用。
- `READY` 與底層是 OS shell 或 bootloader **無關**：只要 profile 的 prompt/`ready_probe` 對得上即可。非 passthrough 的 bootloader command profile 亦同。
  停在 U-Boot 的板子可綁 **`uboot-template`**（`prompt_regex` 匹配 `=>` / `u-boot>` / `CFE>`；其 `ready_probe` 在 passthrough 下不會送出），靜默 30 秒後升 `READY`，然後 `cmd submit --cmd 'printenv'` 下 U-Boot 命令。
- `self_test` / get-state 會在最外層回 `command_capable`。對非 passthrough 的 session，它可分辨「ATTACHED 但本就不可下命令」與「ATTACHED 應可進 READY」；對 passthrough 不適用：`others-template` 的 `command_capable` 為 `false`，仍會在 30 秒靜默後升 `READY`，判讀時請看 `classification: PASSTHROUGH` 與 `passthrough_ready_in_s`。

> 注意：OS profile（prpl/shell）若板子掉進 U-Boot，OS 的 `prompt_regex` 對不上 → **不會** READY（正確：避免把 Linux 命令送進 bootloader）。

### `RELEASED` / `FLASHING`

- `RELEASED`（#54）：`device release` 把 raw 裝置交給外部工具獨佔（如燒錄），broker 關閉 FD、**不自動搶回**、跨 daemon 重啟保留；`device attach` 收回。所屬 template 已改名或刪除的 released 紀錄，會以 `RELEASED` 佔位 session（passthrough、不可下命令）保留阻擋；對該 COM `device attach` 時佔位移除自身並解除阻擋，由 template 偵測在同一 COM 建立正式 session（OD-63）；對佔位 `session bind` 不解除阻擋（回 `released: true`、`recommended_action: device_attach`），開埠失敗時仍交 dynamic 偵測（保留原 COM），有 passthrough fallback template 時在原 COM 留下可重試的 `DETACHED` 列；沒有時不留列（`device attach` 回 `SESSION_NOT_FOUND`），原 COM 保留給該裝置至拔除或 daemon 重啟為止，之後由熱插或重啟重新偵測，COM 依 dynamic 規則重新分配、不保證沿用原 COM（與任何開不了埠的新裝置相同）。詳見 `openspec/specs/device-handoff/spec.md`。
- `FLASHING`（#55）：外部 flasher 經 `/dev/ttyMCU` 認線後 session 進入，期間 `cmd submit` 回 `FLASHING_BUSY`、其他 COM 不受影響、daemon 不死；flash 結束自動恢復先前狀態。詳見 `openspec/specs/mcu-flash-broker/spec.md`。

## Agent / Human Co-work 時序圖

```mermaid
sequenceDiagram
    autonumber
    participant H as Human
    participant D as Daemon
    participant A as Arbiter
    participant B as Bridge
    participant T as Target
    participant G as Agent

    H->>B: raw keys
    G->>D: submit line cmd
    D->>B: suspend human
    D->>A: enqueue cmd
    A->>B: send command
    B->>T: raw command
    H->>B: deferred keys
    T-->>B: stdout + prompt
    B-->>A: prompt back
    A-->>D: done + stdout
    D->>B: resume human
    B->>T: flush deferred
    D-->>G: command result
```

### Human lease 的閒置降級（soft preempt）與孤兒清理

前景命令與檔案傳輸共用 operation admission：競爭的 direct writer 回
`SESSION_BUSY`，正常多 client 的 `command.submit` queue 接受契約不變。
操作中新加入的 console 仍可觀察輸出並經 line broker 提交，但 raw ownership
需等 admission 重開；已接收的人類 raw 輸入會暫存並回放，FLASHING 則保留
原有丟棄輸入政策。詳見 [ownership 契約與測試界線](docs/refine/198-ownership-delivery.md)。

human console（minicom）持有的 interactive lease 是**禮讓**機制、不是硬鎖：

- broker 記錄 human 的**真實鍵入時間**（`last_human_input_at`，只算真人鍵入，不含 broker 週期 probe），
  `self_test` 以此回報 `human_active`（最後鍵入在 `HUMAN_ACTIVE_WINDOW_S = 60s` 內才為 `True`）。
  `human_attached`（是否有 human lease）語意不變。
- agent `interactive-open` 遇到**閒置**（`human_active=False`）的 human lease 時，會 **soft preempt**：
  把 human **降級**（console 不中斷，其鍵入進 deferred buffer），agent 取得控制權；agent 關閉 lease 後
  自動還原 human 並回放暫存輸入。human 仍 active 時則維持 `SESSION_INTERACTIVE_BUSY`、不被打斷。
- **孤兒清理**：minicom 真的關閉（console peer 消失）→ `self_test` 時由 liveness 自動 detach、釋放 lease；
  活著但長時間 idle 的 console 只降級、不自動 detach。要徹底收掉殘留 console，仍用
  `session console-detach` 或 `session recover --force`。

> 這解決了「孤兒 minicom 長期假性佔用 console，導致 agent 取不到互動控制權而卡住」的問題。

## Multi-Agent 競爭時序圖

```mermaid
sequenceDiagram
    autonumber
    participant A1 as Agent A
    participant A2 as Agent B
    participant A3 as Agent C
    participant D as Daemon
    participant Q as Arbiter
    participant B as Bridge
    participant T as Target

    par submit
        A1->>D: slow cmd
    and
        A2->>D: fast cmd
    and
        A3->>D: status / cancel
    end

    D->>Q: queue slow
    D->>Q: queue fast
    Q->>B: run slow
    B->>T: slow command
    T-->>B: slow prompt
    B-->>Q: slow done
    Q-->>D: update record
    Q->>B: run fast
    B->>T: fast command
    T-->>B: fast prompt
    Q-->>D: update record
    D-->>A1: slow done
    D-->>A2: fast done
    D-->>A3: queued / canceled / done
```

## 呼叫流程圖

```mermaid
flowchart TD
    S1["submit"] --> M1{"mode"}
    M1 -->|line| L1["queue"]
    L1 --> L2["send raw command"]
    L2 --> L3["wait prompt"]
    L3 --> L4["return stdout"]
    M1 -->|background| B1["send raw command"]
    B1 --> B2["prompt back"]
    B2 --> B3["capture later RX"]
    B3 --> B4["cmd result-tail"]
    M1 -->|interactive| I1["open lease"]
    I1 --> I2["send raw keys"]
    I2 --> I3["close lease"]
    M1 -->|recover| R1["Ctrl-C"]
    R1 --> R2["Ctrl-D"]
    R2 --> R3["停在 ATTACHED，等待人類或後續 agent 決策"]

    classDef flow fill:#eef7e8,stroke:#4f7a3f,stroke-width:1px;
    classDef warn fill:#fff4e6,stroke:#9a6b25,stroke-width:1px;

    class S1,M1,L1,L2,L3,L4,B1,B2,B3,B4,I1,I2,I3 flow
    class R1,R2,R3 warn
```

## 快速開始

```bash
# 安裝（正式流程）：下載 release bundle、以 SHA256SUMS 驗證後執行 <bundle>/bin/serialwrap setup（額外參數轉給 setup）
./install.sh                     # 最新 release
./install.sh --version 0.4.1     # 指定 release
serialwrap doctor                # 驗證環境
```

- dialout：`sudo usermod -aG dialout $USER`（之後重新登入）。
- **human console 用 `serialwrap-minicom COM0`（`serialwrap setup` 已自動物化到 `~/.local/bin`），不要直接 `minicom -D /dev/ttyUSBx`**（會與 daemon 搶 tty，two-reader）。
- WSL 啟用 systemd：於 `/etc/wsl.conf` 設 `[boot]\nsystemd=true` 後 `wsl --shutdown`（否則 `serialwrap setup` 退回 on-demand）。
- `install.sh` 位於 repo 根目錄（clone repo 或單獨下載該檔）。
- 系統需求：x86_64、glibc >= 2.39（Ubuntu 24.04 以上）、`/usr/bin/python3.12`。`install.sh` 安裝前先檢查，任一項不符即 exit 2 且不改動任何東西。
- `install.sh [--version X.Y.Z] [--bundle <目錄或 .tar.gz>] [--] [setup 參數...]`：未給 `--bundle` 時從 [GitHub releases](https://github.com/hamanpaul/serialwrap/releases) 下載 `serialwrap-<版本>-linux-x86_64.tar.gz` 與 `SHA256SUMS`（未給 `--version` 取最新 release），雜湊不符或 `SHA256SUMS` 缺列即失敗、不執行 setup；解到暫存目錄後執行 `bin/serialwrap setup`，回傳 setup 的 exit code。`--` 之後的參數（以及 `--user`、`--on-demand` 等未知選項）原樣轉給 setup。Python wheel 仍隨 release 發佈，但標準安裝流程不再使用 pipx。
- 離線安裝：把 release tarball 帶到目標機（請自行以 `sha256sum -c --ignore-missing SHA256SUMS` 驗證；`--bundle` 不下載也不檢查 `SHA256SUMS`），執行 `./install.sh --bundle serialwrap-0.4.1-linux-x86_64.tar.gz`；`--bundle` 也接受已解開的 bundle 目錄。
- 本機開發安裝：先由 checkout 建 bundle 再安裝——`scripts/rust/mkbundle.sh --release-bundle --profile release --out /tmp/sw-bundle && ./install.sh --bundle /tmp/sw-bundle`；單純 `./install.sh` 安裝的是已發佈的 release，不是 checkout。
- 升級前先關閉所有透過 serialwrap 附加的互動 console；session 忙碌時 `setup` 會以 `SESSION_BUSY` 拒絕，並列出每個忙碌 session 的原因與建議處置。
- 舊版 0.3.x（pipx）使用者升級：直接執行新的 `install.sh` 即可，不需 pipx 步驟。可在 0.3.x daemon 仍在執行時升級，並明確帶入目前的監管模式（`--user`、`--system --with-sudo`、`--on-demand`）。先以 `serialwrap daemon stop` 停止再升級亦可，但 setup 不會代為啟動原本已停止的 daemon：請以 `serialwrap service start`（systemd）或 `serialwrap daemon start`（on-demand）啟動後執行 `serialwrap doctor`。setup 會接管 `~/.local/bin/serialwrap` 與 `serialwrapd` 入口，保留 `config.yaml`、profiles 與 `state.json`。偵測到舊 pipx 安裝時，安裝程式會提示可執行 `pipx uninstall serialwrap`，不會自動移除。
- Windows bundle 的每次 `setup`／update 都依當下 User PATH 值與登錄型別重新計算順序，把固定安裝根的 `bin` 排在 PATH 最前，並排在其他含 `serialwrap.exe` 的目錄之前；保留其餘項目及登錄型別、舊 exe 且不改 System PATH。第一次實際調整前，會在安裝根的 `user-path-original.json` 記錄原始值與登錄型別，之後不覆寫；發生調整時 setup 會列出調整內容及紀錄檔位置。請關閉並重新開啟終端載入新 PATH。`setup --rollback` 只切換安裝檔案，User PATH 保持不變。PATH 寫入或環境廣播失敗時，bundle 安裝仍完成並回報 `user_path_update_failed`，請重新執行 `serialwrap setup`。

  要手動還原第一次調整前的 User PATH，請以 PowerShell 讀取安裝根下的 `user-path-original.json`，依 `present` 決定還原或移除 `HKCU\Environment\Path`，並依 `expandable` 將登錄型別設為 `REG_EXPAND_SZ` 或 `REG_SZ`。英文段落的 PowerShell 範例可直接套用；還原後請登出再登入 Windows，讓新行程載入原值。
- **升級與確認 daemon 跑的是哪份程式碼**：bundle 安裝會執行 `serialwrap setup`；版本字串（例如 `0.4.1`）在 release 與分支 build 間相同，所以 `serialwrap --version` 另印程式碼指紋，例如 `serialwrap 0.4.1 (code 1a2b3c4d5e6f)`。`serialwrap daemon status` 的 `code_fingerprint` 與 `code_path` 說明 daemon 啟動時載入的程式碼及位置。指紋不一致時，CLI 於 stderr 警告，`doctor` 回報 advisory `daemon_code_current`。Rust 0.5.1 新增 Rust-only advisory `profile_template_fields`；它只比對出貨 `profiles/default.yaml` 與指定目錄的單一 `default.yaml`，對共同 template 比較頂層欄位是否存在，不比較值與巢狀欄位，空值與 `null` 仍算存在。結果以 `matched`、`missing_fields`、`not_materialized`、`unavailable`、`no_common_templates` 表示，另帶 `missing_fields`、`compared_templates`、`reason`；不可比較時該 check 為 `ok=false`，但 advisory 不改整體 doctor 結果或 exit code，也不代表 daemon 已載入／重讀檔案。OD-33 依執行前選定的受版控情境，只在 check 唯一、可比較且缺漏映射精確相等時放行。p290 的 `p290-template-migration-v1` 只在管理目錄中缺 `timeout_recovery_keys` 的 `platform: prpl` template 插入 `[CTRL_C]`，含使用者改名的 template；其他平台與 target 不遷移。已有值（包含 `null`）不覆寫，採精確位元組插入並於 stderr 回報；檔案失敗則 setup 失敗且保留該檔原文，降級也保留補入欄位。systemd-system 先遷移 `/etc/serialwrap/profiles` 再以 no-clobber 複製套件資產。服務 active 且指紋不同時，setup 依狀態自動 restart，輸出 `daemon_code`；systemd-system 未帶 `--with-sudo` 時把指令列入 `pending_sudo`。`--no-restart`、flash、模式轉換、service inactive 與 on-demand 條件不會觸發自動 restart。細節見[規格 §8.7](docs/serialwrap-spec.md)。
- **升級與確認 daemon 跑的是哪份程式碼**：bundle 安裝會執行 `serialwrap setup`；版本字串（例如 `0.4.1`）在 release 與分支 build 間相同，所以 `serialwrap --version` 另印程式碼指紋，例如 `serialwrap 0.4.1 (code 1a2b3c4d5e6f)`。`serialwrap daemon status` 的 `code_fingerprint` 與 `code_path` 說明 daemon 啟動時載入的程式碼及位置。指紋不一致時，CLI 於 stderr 警告，`doctor` 回報 advisory `daemon_code_current`。Rust 0.5.1 新增 Rust-only advisory `profile_template_fields`；它只比對出貨 `profiles/default.yaml` 與指定目錄的單一 `default.yaml`，對共同 template 比較頂層欄位是否存在，不比較值與巢狀欄位，空值與 `null` 仍算存在。結果以 `matched`、`missing_fields`、`not_materialized`、`unavailable`、`no_common_templates` 表示，另帶 `missing_fields`、`compared_templates`、`reason`；不可比較時該 check 為 `ok=false`，但 advisory 不改整體 doctor 結果或 exit code，也不代表 daemon 已載入／重讀檔案。OD-33 依執行前選定的受版控情境，只在 check 唯一、可比較且缺漏映射精確相等時放行。p290 的 `p290-template-migration-v1` 只在管理目錄中缺 `timeout_recovery_keys` 的 `platform: prpl` template 插入 `[CTRL_C]`，含使用者改名的 template；其他平台與 target 不遷移。已有值（包含 `null`）不覆寫，採精確位元組插入並於 stderr 回報；檔案失敗則 setup 失敗且保留該檔原文，降級也保留補入欄位。systemd-system 先遷移 `/etc/serialwrap/profiles` 再以 no-clobber 複製套件資產。服務 active 且指紋不同時，setup 依狀態自動 restart，輸出 `daemon_code`；systemd-system 未帶 `--with-sudo` 時把指令列入 `pending_sudo`。`--no-restart`、flash、模式轉換、service inactive 與 on-demand 條件不會觸發自動 restart。細節見[規格 §8.7](docs/serialwrap-spec.md)。
- 既有 on-demand TCP 客戶端請用 `serialwrap setup --on-demand` 或 `./install.sh --on-demand` 保存 endpoint；auto 安裝可能切換至 systemd，詳見[適用範圍與限制](docs/setup-tcp-endpoint.md)。
- 設定讀取順序為 `SERIALWRAP_CONFIG` → `~/.config/serialwrap/config.yaml` → 存在時的 `/etc/serialwrap/config.yaml`；系統設定檔唯讀，寫入落在 `SERIALWRAP_CONFIG` 或使用者設定檔。
- 新建執行期目錄權限依 process umask 決定；Unix socket 維持 `0660`，可設定 `SERIALWRAP_SOCKET_GROUP` 指定 socket 群組。
- `daemon restart` 在 systemd 模式等同 `service restart`；on-demand 模式會先停止並確認舊 daemon 結束，再以相同 endpoint 啟動。
- daemon 持有裝置時不可再直接開 tty，請走 `serialwrap session console-attach` 或 `device release`（BC-04：POSIX 以 `flock`＋`TIOCEXCL` 獨占並於任何 I/O 前重掃 holder；衝突開啟回 `DEVICE_STILL_HELD`，附 `pids` 與 `holder_unknown`）。
- `device release` 的 drain 等待上限為 3 秒：逾時仍未收到成功的 handle 關閉回條時，RPC 回 `error_code=DRAIN_STALLED`（附 `drain_stalled: true`、`drain_timeout_epoch`），session 維持 `RECOVERING`，**不要**讓外部工具開啟該裝置。以 `serialwrap session list` 輪詢，只有 `RELEASED` 才交接；上限到期仍為 `RECOVERING` 時停止輪詢，交由操作員檢查 daemon 與 handle。晚到的成功回條仍會完成 release 並持久化；再次 `device release` 不會加速完成，`DRAIN_STALLED` 不可盲目重試（`retryable: "no"`）。

```bash
# 啟動 daemon 後快速驗證
serialwrap daemon status
serialwrap session list

# 首次綁定並 attach
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<target-by-id>
serialwrap session attach --selector COM0

# 送前景命令
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
serialwrap cmd status --cmd-id <cmd_id>
```

## Profile 與目標綁定

`profiles/*.yaml` 以 template + targets 定義 platform、prompt、login、ready probe 與 UART 參數。

內建 `smart4R-profile` 支援 Smart 4 Typ A/B 的隱藏 console lock。請用 explicit
target 或 pin 綁定實體 UART；動態偵測會跳過解鎖 profile。解鎖值由 daemon 環境中的
`SMART4R_CONSOLE_UNLOCK` 或私有 `env_file` 提供，YAML 僅存 `console_unlock_env`
與 `console_unlock_idle_s: 5`。Attach 與 reboot recovery 等待實際 RX 靜默五秒後
才 probe；已有 shell prompt 時跳過 secret，遇 CFE prompt 則拒絕送字元。獨立 nonce
輸出確認 READY，unlock TX 不寫入 WAL。精確命令 `echo b > /proc/sysrq-trigger`
也會進入 reboot recovery。其他 profile 保留既有 boot quiet 行為。部署與時序證據
見 [Smart4 console lock](docs/smart4-console-lock.md)。

Rust 0.5.1 缺少 unlock secret 時只被動確認目前 shell prompt；若 prompt 不可見，
維持 `CREDENTIALS_UNRESOLVED` 且零 TX，不送空行。若需 Enter 喚出 prompt，先由
human console 送 Enter，再手動 attach/recover。Python 0.4.x 行為不變。

**targets 區段為可選**：若省略或留空，daemon 會在偵測到新 UART 裝置時，自動使用 `detect_template()` 比對各 template 的 `prompt_regex` / `login_regex`，匹配成功即動態建立 session；全不匹配則 fallback 到 passthrough。已有 explicit binding 的裝置仍走原本路徑，不受影響。

### session pin / unpin（動態裝置 profile 持久化，#95）

`serialwrap session pin --selector <COM|alias|by-id|by-path> --profile <name>` 把裝置釘到指定 profile（最高優先，繞過動態偵測，跨重啟保留）；`serialwrap session unpin --selector <...>` 解除 pin（保留自動 sticky）。

- **同款晶片（如 CH340）by-id 相同時，務必以 `/dev/serial/by-path/...` 當 selector**，避免 pin/sticky 張冠李戴（與既有 binding 規範一致）。
- profile 解析優先序：pin > sticky（偵測達 READY 後自動記住）> 動態偵測 > others-template fallback。
- `session list` 的 `profile_source` 欄位顯示來源：`pin` / `sticky` / `detected` / `fallback` / `yaml-target`。
- 錯誤碼：`UNKNOWN_PROFILE`（profile 名不存在）、`PROFILE_IS_EXPLICIT`（對 YAML explicit-target 裝置 pin/unpin）、`DEVICE_NOT_FOUND`（selector 解析不到裝置）、`INVALID_ARGS`（缺 selector/profile）。
- **生效時機（#181 起）**：pin/unpin 寫入後**不主動**重新 attach，但**下一次 attach 就會套用**——對已存在的 session 執行 `serialwrap session clear --selector <COM>` 即可，不必重啟 daemon。pin 命中時繞過偵測（不開 PROBE bridge），session_id 依新 profile 名重算（如 `others-template:COM2` → `prpl-template:COM2`），COM 號、`act_no`、`device_by_id` 與使用者自訂 alias 均保留，掛在該 session 上的 human console 也不會被丟掉。
- **fallback 是暫時分類（#181）**：掉進 `others-template` 的 session 多半是 attach 當下板子還在噴 boot log、根本沒量測過（`last_probe_at` 為 `null`），而它的空 `ready_probe` 會讓 `command_capable` 永久為 false。因此 `profile_source` 為 `fallback` 的 session 在**下一次 attach 時會再偵測一次**；`yaml-target` / `sticky` / `detected` 是宣告過或量測過的，一律不重解析。偵測會送 `\n`，故 boot quiet window（U-Boot autoboot 保護，#130）內跳過。
- **卡在 fallback 時的排查順序**：`serialwrap session self-test --selector <COM>` → 若回 `recommended_action: "pin_profile"` 與 `suggested_profile`，照它給的 `session pin` + `session clear` 兩行套用即可。`command_capable` 純粹由 profile 的 `ready_probe` 決定，**與 session state 或 console 是否被佔用無關**（COM 掛著 console 一樣能下命令），不要往「session 被佔用」的方向排查。

### Dynamic session alias

以 `serialwrap alias set --session-id <session_id> --alias <名稱>` 設定目前 session 名稱；以 `serialwrap alias assign --by-id <by-id> --alias <名稱>` 將名稱綁到裝置。優先序為 by-id 自訂 alias > session 自訂 alias > `<template>+<編號>` 自動 alias。生效名稱會跨 daemon 重啟與 pin template 切換保留；selector 只接受目前生效 alias、session_id 或 COM。符合 `COM[0-9]+` 或 `<profile>:COM[0-9]+`（不分大小寫）的名稱是保留 selector，`alias set`／`alias assign` 一律回 `INVALID_ARGS`；升級時既有 state 中這類列會停用、保留供診斷，且不得遮蔽實際 COM。`serialwrap alias list` 顯示 `effective` 與 `conflict`。同名衝突由先登錄者保留名稱，後續 session 使用自動 alias；公開 `alias set` 若發現名稱已由另一個 session 持有，無論任一方是 dynamic／pin 還是 explicit YAML target，都回 `INVALID_ARGS` 且不改動兩端生效 alias。除公開設定的衝突以外，YAML `targets` 繼續採用 YAML 設定的 alias。

### COM 編號確定性綁定 by-id（#100）

dynamic 自動偵測 session 的 COM 編號**依裝置 by-id 字典序確定性分配**：daemon startup 在 spawn 並發 attach threads 之前，先對「當下在線的 dynamic 裝置」一次排序配好 COM rank，因此 **restart 後 COM↔實體板的對應穩定不變**，不再隨並發 attach 完成順序對調。

- **rank 作用域只限 dynamic 自動偵測 session**。explicit YAML `targets` 指定的 COM、`session bind` / `_binding_overrides` 綁定、RELEASED 的裝置都是權威來源，排除在 rank pool 外、COM 不被覆寫。
- **runtime hotplug**：不同 by-id 的板插入時繼承空出的 DETACHED 槽（維持原 COM 名）；同 by-id 重接總是拿回自己原槽；active session 的 COM 名在 daemon 存活期間不變。
- **同款晶片（如 CH340）by-id 衝突的 by-path tiebreak**：排序鍵已預留 by-path 次序骨架，但 end-to-end 完整支援為 **TODO**（待 `DeviceInfo.by_path` 接上資料來源）；在此之前 rank 僅依 by-id。
- **on-demand `session renumber`（執行期把漂移的 COM snap 回排序）已 defer 至 follow-up（#103）**：強制重編 active session 牽動 bridge callback / flash state / lease reverse-link，須改以「拆 bridge → 改號 → 重 attach」另案重做。現階段如需重排，以 daemon restart 為暫時手段。

## Session Template 架構圖

```mermaid
flowchart LR
    DEF["defaults<br/>max_sessions: 16"]
    ENV1["OPI.env"]
    ENV2["brcm.env"]
    OVR["state.json"]
    SES["runtime session"]
    DEV["/dev/serial/by-id/*"]

    subgraph CFG["profiles.yaml"]
        subgraph TPL["profiles"]
            P1["prpl-template"]
            P2["op3-template"]
            P3["brcm-template"]
            P4["others-template<br/>(passthrough fallback)"]
        end
        subgraph TGT["targets (可選)"]
            T0["explicit binding<br/>COM→profile→device"]
        end
    end

    subgraph AUTO["auto-detect"]
        DT["detect_template()"]
        DYN["動態建立 session<br/>_session_from_template()"]
    end

    DEF --> P1
    DEF --> P2
    DEF --> P3
    DEF --> P4
    ENV1 --> P2
    ENV2 --> P3
    T0 --> SES
    OVR --> SES
    DEV --> DT
    P1 --> DT
    P2 --> DT
    P3 --> DT
    DT --> DYN
    P4 -.-> DYN
    DYN --> SES

    classDef cfg fill:#e8f1ff,stroke:#335c99,stroke-width:1px;
    classDef profile fill:#eef7e8,stroke:#4f7a3f,stroke-width:1px;
    classDef runtime fill:#fff4e6,stroke:#9a6b25,stroke-width:1px;
    classDef detect fill:#ffeef0,stroke:#993333,stroke-width:1px;

    class DEF,ENV1,ENV2,OVR cfg
    class P1,P2,P3,P4,T0 profile
    class SES runtime
    class DT,DYN detect
```

```yaml
defaults:
  log_dir: "~/b-log"           # 全域 agent log 預設目錄
  max_sessions: 16             # 動態 session 上限

profiles:
  prpl-template:
    platform: prpl
    prompt_regex: "(?m)^root@prplOS:.*# "
    ready_probe: "echo __READY__${nonce}"
    uart:
      baud: 115200
      data_bits: 8
      parity: N
      stop_bits: 1
      flow_control: none
      xonxoff: false
  op3-template:
    platform: shell
    prompt_regex: ".*[$#] $"
    login_regex: "(?mi)^.*login:\\s*$"
    password_regex: "(?mi)^password:\\s*$"
    user_env: "SW_OPI_U"
    pass_env: "SW_OPI_P"
    env_file: "OPI.env"
    ready_probe: "echo __READY__${nonce}"
    uart:
      baud: 115200
      data_bits: 8
      parity: N
      stop_bits: 1
      flow_control: none
      xonxoff: false
  brcm-template:
    platform: bcm
    # #174：錨定行首＋排除連續 '#'/'>' 裝飾線（BDK login banner 的 "#####" 分隔行
    # 與 CEVENT 洪流都不會誤配成 prompt）。可用 `serialwrap profile test` 離線驗證。
    # #224：接受裸提示符前的水平空白（如 " > "），仍排除連續 '#'/'>' 裝飾線。
    prompt_regex: "(?m)^(?:[ \\t]*|.*[^>#\\s])[>#][ \\t]*$"
    login_regex: "(?mi)login:\\s*$"  # 勿錨定行首：getty 是 "<hostname> login: "（#174）
    password_regex: "(?mi)password:\\s*$"
    post_login_cmd: "sh"         # 登入後自動執行，從 BCM shell (>) 切到 Linux shell (#)
    user_env: "BRCM_USER"
    pass_env: "BRCM_PASS"
    env_file: "brcm.env"
    timeout_s: 15
    ready_probe: "echo __READY__${nonce}"
    uart:
      baud: 115200
      data_bits: 8
      parity: N
      stop_bits: 1
      flow_control: none
      xonxoff: false
  others-template:
    platform: passthrough
    prompt_regex: ".*"
    login_regex: "$^"
    password_regex: "$^"
    ready_probe: ""
    uart:
      baud: 115200
      data_bits: 8
      parity: N
      stop_bits: 1
      flow_control: none
      xonxoff: false

# targets 區段為可選：省略 → 全走動態偵測
# 有 explicit 綁定的裝置可寫在這裡：
# targets:
#   - act_no: 1
#     com: COM0
#     alias: my-prpl
#     profile: prpl-template
#     device_by_id: /dev/serial/by-id/usb-FTDI_...
```

`prpl-template` 預設改成匹配 `root@prplOS:/#` 這種 prompt prefix，而不是要求 prompt 必須單獨佔一整行。這樣在 prompt 後面立刻接 driver / kernel log 的情況下，line mode 仍能正確收尾；`ready_probe` 也維持最小 `echo __READY__${nonce}`，避免在沒有 `whoami` 的 target 上增加噪音。

`op3-template` 沿用 generic shell login 模型，適合 Orange Pi / Debian shell。`user_env` / `pass_env` 是每個 profile 自己指定的登入帳密環境變數名稱。CLI / daemon 不會把密碼寫進 YAML 或 WAL。`env_file` 指向同目錄 env 檔，帳密在每次 session attach 時**per-session 解析**，不會污染 daemon 全域環境。不同 COM 可以用不同的 `env_file`，達到 per-session 帳密隔離。

`brcm-template` 用於 Broadcom 原生平台（如 BCM968575）。登入後 target 進入 BCM CLI shell（提示符 `>`），需要再執行 `sh` 才會進到 Linux shell（`#`）。`post_login_cmd: "sh"` 讓 daemon 在成功登入後自動送出此命令，完成兩階段切換。`timeout_s: 15` 因為 Broadcom 登入流程較慢而加長。

提示符前後可以有 space／tab，例如 ` > ` 與 ` # `；`prompt_regex` 保留行首錨定並排除連續 `#`／`>` 的 banner 裝飾線。已有 profile 的安裝需同步更新其 `brcm-template.prompt_regex`（可用 `serialwrap profile test` 離線驗證），並在 daemon 重新載入後才會生效；只更新套件不會讓已載入的 session 自動採用新設定。

建議把 env 檔直接放在 profile 旁邊，例如：

```bash
# profile 目錄：pipx/XDG 安裝為 ~/.config/serialwrap/profiles；systemd-system 安裝為 /etc/serialwrap/profiles
cat > "$HOME/.config/serialwrap/profiles/OPI.env" <<'EOF'
SW_OPI_U='haman'
SW_OPI_P='your-password'
EOF

# systemd 模式用 service 重啟讓 daemon 重讀（`serialwrap daemon start` 在 systemd 模式已自動 route 到 `service start`，重啟仍用 `service restart` 最直接）
serialwrap service restart
```

`sw_core/assets/profiles/default.yaml` 的 `op3-template` 已內建 `env_file: "OPI.env"`，相對路徑會以該 YAML 所在目錄解析。daemon 啟動時，runtime env 會先保留目前 shell 的環境，再依序嘗試載入 `~/OPI.env` 與 `profile_dir/OPI.env`；因此像 `SERIALWRAP_WAL_DIR="$HOME/b-log"` 這類 runtime 設定，放在 `~/.config/serialwrap/profiles/OPI.env` 也會生效。若 profile 沒有宣告 `env_file`，`login_fsm` 仍會從 daemon 的 `os.environ` 讀取帳密（向後相容）。若要完全指定來源，也可以用 `SERIALWRAP_DAEMON_ENV_FILE` 指向包含 runtime 設定的 env 檔。

若 shell device 已經自動登入，`serialwrap` 會直接用 prompt + `ready_probe` 驗證；若先看到 `login:` / `password:`，則會依 `user_env` / `pass_env` 自動登入。像 Orange Pi 常見的 `orangepi3 login:`，建議 `login_regex` 用 `(?mi)^.*login:\\s*$`。

`others-template` 使用 `platform=passthrough`。attach 時不做 prompt/login/ready 限制，只建立 broker bridge，讓 `ttyUSB` 與 broker 建出的 `ttyPTS` 直接透傳；這類 session 經 pin／explicit target 選定後 attach 時不 login、不送 probe，零 TX 停在 `ATTACHED`（動態偵測仍會先送一個 `\n` 探測，見「`ATTACHED` vs `READY`」一節），適合不認識的設備先用 minicom/human console 觀察；連續 30 秒無 RX 後會自動升 `READY`，之後可下命令（建議以 `cmd submit --completion-regex` 指定完成條件）。

### 範例：debug probe（如 TI XDS110）passthrough explicit target（#186）

TI XDS110 這類 debug probe 是 composite USB 裝置，會列舉出兩個 CDC-ACM 介面（application
console + auxiliary data port），兩者都沒有 Linux shell prompt，動態偵測只會不斷收到
`PROMPT_UNAVAILABLE`。以下是一份可直接放進 `profiles/*.yaml` 的 explicit target 範例
（`<FW_VERSION>` / `<PROBE_SERIAL>` 為佔位符，換成實際探棒的值）：

```yaml
profiles:
  xds110-passthrough:
    platform: passthrough
    prompt_regex: ".*"
    login_regex: "$^"
    password_regex: "$^"
    ready_probe: ""
    uart:
      baud: 921600        # 實測值：許多 debug probe 的 application console 不是 115200，
                           # 套用前務必先用 human console 量測，不要照抄模板預設值
      data_bits: 8
      parity: N
      stop_bits: 1
      flow_control: none
      xonxoff: false
targets:
  - act_no: 1
    com: COM0
    alias: probe-console
    profile: xds110-passthrough
    device_by_id: /dev/serial/by-id/usb-Texas_Instruments_XDS110__<FW_VERSION>__Embed_with_CMSIS-DAP_<PROBE_SERIAL>-if00
```

兩個容易踩到的坑：

1. **探棒韌體版本內嵌在 by-id 字串裡**：`XDS110__<FW_VERSION>__...` 這段版本號是 by-id
   路徑的一部分，探棒韌體升級後整串 by-id 會變，`targets` 的綁定會安靜地永久失效——
   session 停在 `DETACHED`，症狀跟「裝置沒插」完全一樣、沒有任何診斷指出原因。升級探棒
   韌體後務必回來同步更新這裡的 `device_by_id`（相關硬化建議見 issue #186）。
2. **UART baud 不是模板預設的 115200**：debug probe 的 application console 實際 baud
   常常更高（本例實測 921600）。套用 `prpl-template` 之類假設 115200 的模板會導致完全
   收不到可辨識的 prompt，`session list` 的 WAL rx 計數會停在 0；`prpl-template` 也會
   對這種非 Linux shell 的 console（如 OpenThread 的 `>` prompt）持續 `PROMPT_UNAVAILABLE`
   reprobe。應改用像上面這種 `platform: passthrough` 的專用 profile，並先用 minicom
   手動量測正確 baud 再套用。

### Auto-detect 流程

當 DeviceWatcher 偵測到新 UART 裝置且沒有任何 explicit binding 匹配時，daemon 會自動執行 template 偵測：

1. 用預設 UART 參數（115200/8N1）開啟臨時 bridge
2. 送 `\n`（空命令）到 UART，等待 3 秒收集輸出
3. 依 profiles YAML 定義順序（passthrough 排最後），依序嘗試各 template 的 `prompt_regex` → 匹配即選定
4. 若 prompt 不匹配但 `login_regex` 匹配 → 選為候選
5. 全不匹配 → fallback 到 passthrough
6. 動態分配 COM 編號（COM0, COM1, ...），建立新 session

偵測結果**不會持久化**：每次裝置出現都重新偵測。`max_sessions`（預設 16）限制同時存在的 session 數量。

`device_by_id` 支援 `/dev/serial/by-id/` 與 `/dev/serial/by-path/` 兩種穩定識別方式。若多張板使用同款 USB-Serial 晶片（如 CH340），`by-id` 無法區分，建議改用 `by-path`（基於物理 USB port 路徑，不隨列舉順序變）。

常用查看：

```bash
serialwrap device list
serialwrap session list
serialwrap session self-test --selector COM0
```

## 命令模式

### 1. `line`

適用 `ifconfig`、`wl assoc`、`cat /proc/...` 等會回 prompt 的命令。

```bash
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
serialwrap cmd status --cmd-id <cmd_id>
```

`command.get` 會直接帶 `stdout`。

未指定 `--completion-regex` 的 agent `line`／`background` 命令，會以完整命令
echo 作為 prompt 搜尋下界；完成與 stdout 擷取共用同一份 RX snapshot，支援
prefix prompt，echo 前的文字不納入一般 stdout。既有 epoch 字面 evidence 可來
自可辨識 READY probe 輸出（獨立 nonce 行後立刻接回 probe 前同一 prompt）。
evidence 遺失、被拒或 PS1 改變時，前綴固定為 echo 所在行真實行首到 echo
起點的完整清理字面，不剝除舊 evidence、不只取 suffix；與 TX 同 epoch、仍在
RX window 且行首可證明時可往 TX 前延伸。前綴須完整符合目前 profile regex、
含至少一個字母或數字，且 echo 後最後一行行首到 snapshot 尾端重現完全相同
字面，才能完成並原子更新 evidence；互證不成立時，只有既有 evidence 與 tail
完整相等才可完成，否則回 partial。跨 TX 前綴遇 human TX 訊號時走既有 human
路徑；同一 snapshot 仍有 human job 在途或 submit 尚待 observer 登錄時也不以此
學習。這些訊號消失後以 revision 變動重新評估，不新增 TX 閘門；只把
`Path => ` 當命令輸出時不得學成 evidence。精確 `router => ` 與 `router=> `
均可由上述可信來源證實。無換行 stdout 只有在已找到本命令 echo 時，才以
已知、至少含字母或數字的完整 prompt suffix 裁切，因此 `printf abc` 回傳
`abc`，U+0000 原樣保留；只含空白與符號的 `=> `、`> `、`# ` 只在行首接受，
不成為 evidence，也不裁切同行 stdout。沒有 human TX 交錯時，無 echo 終端不要求
evidence；目前 profile regex 必須從最後一行真實行首完整匹配到 snapshot 尾端。
同行 `abcroot@t:/# ` 仍只是候選。候選指最後一行完整符合 prompt regex、
snapshot 尾端等於已知 prompt 字面，或可辨識的純符號短 suffix；有候選
但身分不足時到原期限回 `PROMPT_TIMEOUT`／partial 且不送救援鍵，無 human 且
完全沒有候選時維持 9af187ca 的既有 recovery 與 TX。若必要 post-TX RX
已確定被有界視窗修剪，回 `ok:true`、`partial:true` 且不帶 error_code。相容限制：echo 之後的
第一行恰好等於命令、而且後面還有輸出時，視為重複 echo 並刪除；需要保留
這種輸出時，請使用 `completion_regex` 或 marker。若 echo 前綴所在行首已被
修剪、prompt 與 echo 不同行，或同一行連續 prompt，目前不由後段 suffix
恢復 evidence，身分不足的候選保守回 partial。

對於沒有回 shell prompt 的 noisy console，`cmd submit --completion-regex` 可在
`line` 或 `background` 模式等待命令專屬的 producer 完成標記。請使用每次新產生、
錨定行首的標記，包含數字 exit code 與獨立 END 行；命令 echo 本身不算完成證據。
Regex 必須可編譯、不超過 1024 UTF-8 bytes 且不能匹配空串；無效值在排隊／TX 前
回 `INVALID_COMPLETION_REGEX`。省略時沿用等待 prompt 的行為。Stdout 仍以 profile
prompt 擷取，但只裁切完成標記之後的 prompt，保留早先 prompt redraw 之後的結果
與完成標記供呼叫端驗證；`command.get` 與 WAL META 記錄設定，
reboot 保留既有 recovery 流程。詳見[命令完成條件](docs/command-completion.md)。

broker 只認單獨一條的 reboot（`reboot`、`systemctl reboot`、`shutdown -r`、
`echo b > /proc/sysrq-trigger`）。`firstboot -y && reboot`、`sysupgrade …` 這類串接或自帶重開機的命令，
請加 `cmd submit --expect-reboot`（RPC `command.submit` 的布林 `expect_reboot`）：不管命令文字，
一律走 reboot 路徑（送出當下 arm boot quiet window、不送 Ctrl-C／Ctrl-D、由 recovery 等板子回 `READY`）。
沒帶旗標時，串接的 reboot 仍當一般命令執行，submit 回應多一則非致命 `CHAINED_REBOOT_WARNING`，
執行行為不變。`--mode interactive` 帶旗標會被拒絕（`EXPECT_REBOOT_MODE_UNSUPPORTED`），非布林值回
`INVALID_EXPECT_REBOOT`，同時帶 `--completion-regex` 時 reboot 優先（regex 不使用），旗標不繞過
`AUTOBOOT_QUIET`。`--cmd-timeout` 要涵蓋 reboot 之前那一段的耗時。submit 回應回聲 `expect_reboot: true`，
`command.get` 回報此設定。詳見[明示 reboot](docs/expect-reboot.md)。

**命令限制**：命令字串不得含有 `\n` 換行字元，否則回傳 `CMD_CONTAINS_NEWLINE`。命令長度（UTF-8 位元組）> 4 KB 回 warning（`CMD_LENGTH_WARNING`），> 16 KB 拒絕（`CMD_TOO_LONG`）；broker 對命令內容不做截斷。注意這是 **broker 對單一 `--cmd` 參數的上限**，與 **target 端 tty line buffer（常見 4096 bytes）的物理單行限制**是兩回事——即使 broker 接受，過長單行仍可能在 target 端被截斷；Rust daemon 的 session profile 設了 `max_console_line_chars` 時，超過的 `cmd submit` 改在提交時回 `CMD_TOO_LONG`（`limit` 為該 profile 的值；這個上限以 profile 設定為準，不在 `limits` 欄位中）。broker 的全域上限可由 `serialwrap daemon status` 回應的 `limits` 欄位執行期查詢（`max_submit_cmd_bytes`／`warn_submit_cmd_bytes`／`reject_error_code`／`newline_error_code`／`warning_code`／`newline_forbidden`），client 不需硬編碼（#129）。

**長命令與期限**：`--cmd-timeout`（預設 10 秒）是命令在 broker 內的總期限，即使命令一直有輸出，到點仍進恢復流程。profile 的 `timeout_recovery_keys` 決定送鍵順序；語言層預設為 `[CTRL_C]`，出貨的 `prpl-template` 也明列 `[CTRL_C]`。target 未設定或為 `null` 時繼承 template；template 未設定或為 `null` 時使用預設。明確設定 `[CTRL_C, CTRL_D]` 才會送 Ctrl-D（它在已登入 shell 等於登出）；`[]` 不送任何救援鍵。救援流程一律使 deferred human 輸入失效；若沒有救回 prompt，仍回 `PROMPT_TIMEOUT`、session 轉 `ATTACHED`。`READY` 時的 `session recover` 使用同一清單。另有靜默上限 `min(--cmd-timeout, 30 秒)`：一個等待窗內完全沒有新 RX 即視為靜默，同樣進恢復流程。`--expected-duration` 只把總期限延長為 `max(--cmd-timeout, --expected-duration)`，**不延長靜默上限**，適合 `make`、`python -m unittest` 這類持續有輸出的長命令：

```bash
serialwrap cmd submit --selector COM0 --mode line --source agent:ci \
  --cmd "python3 -m unittest discover -s tests -v" \
  --cmd-timeout 30 --expected-duration 300
```

會靜默的長命令（如 `sleep 60`）請在板上用 `setsid sh -c '…' </dev/null >/dev/null 2>&1 &` 丟背景，再以短命令輪詢結果；`--mode background` 與 `line` 共用同一段期限邏輯，不是長命令的出口。歷史設計記錄見 [`docs/design-heartbeat-keepalive.md`](./docs/design-heartbeat-keepalive.md)。

### 2. `background`

適用 prompt 很快回來、後續內容會持續吐出的命令。

```bash
serialwrap cmd submit --selector COM0 --mode background --source agent:bg --cmd "wl assoc scan"
serialwrap cmd status --cmd-id <cmd_id>
serialwrap cmd result-tail --cmd-id <cmd_id> --from-chunk 0 --limit 200
```

`background` capture 在命令終態後，才會從命令完成與其後最後一次 RX 的較晚時點起算 quiet window，屆期由 actor 封口；命令執行期間即使靜默超過 quiet window 也會維持 active。`command.result_tail` 是純讀取，不影響收尾時機。新的前景／互動命令開始或 session detach 時仍會立即封口。

若命令在 prompt timeout 路徑失敗，`cmd result-tail` 仍會保留 terminal `status` / `error_code`，並盡量回傳已緩衝的 partial chunk，不再直接掉成 `CMD_NOT_FOUND`。

### 3. `interactive`

適用 `menuconfig`、`top`、`vi` 等需要持續送按鍵的場景。

```bash
serialwrap session interactive-open --selector COM0 --owner agent:menu --command "menuconfig"
serialwrap session interactive-send --interactive-id <interactive_id> --data down --encoding key
serialwrap session interactive-send --interactive-id <interactive_id> --data enter --encoding key
serialwrap session interactive-status --interactive-id <interactive_id>
serialwrap session interactive-close --interactive-id <interactive_id>
```

`--encoding key` 目前支援：`enter`、`tab`、`escape`、`ctrl-c`、`ctrl-d`、`up`、`down`、`left`、`right`。

#### 來源標籤（`--source`）

`--source`（`cmd submit`／`file push`／`file pull`／`device release`）不只是追蹤標籤：
daemon 依 RPC 原始來源決定命令逾時（沒等到 prompt）時怎麼處理。
`session interactive-open --owner` 只標示 lease 擁有者，不授予命令的 human 權限。

| 前綴 | 歸類 | 命令逾時時 |
|------|------|-----------|
| `agent:<名>`；`agent`、`codex` 等其他任何字串 | agent | 依 profile 的 `timeout_recovery_keys` 順序送鍵（預設只有 CTRL-C）；boot quiet window 內不送按鍵 |
| RPC 原始來源恰為 bare `human`／`human:` | 正規化為 `human:cli`；依 OD-74 為 human | **不送任何按鍵**，命令逾時升級成 interactive lease；可通過 human gate |
| 明寫 `human:<名>`（包括 `human:cli`） | 顯示分類為 human；依 DF-02 為 agent | 逾時與 boot quiet gate 照 agent 處理；`source_class` 不授權 |
| `system`、`system:*` | 保留 | daemon 內部（強制恢復、self-test、登入探測）專用，外部呼叫回 `SOURCE_RESERVED` |

- 只有 RPC 原始輸入恰為 bare `human` 或 `human:`（沒名字）才依 OD-74 **正規化為 `human:cli`**
  並取得 human gate／逾時行為；成功回應帶 `source`（正規化後的值）與 `source_normalized_from`
  （原字串）。明寫 `human:<名>`（包括 `human:cli`）依 DF-02 照 agent gate／逾時處理；
  `source_class` 僅供顯示，不授權。`session interactive-open --owner` 不正規化 bare `human`。
- `system`／`system:*` 由 CLI 與 daemon 兩端拒絕（`error_code: SOURCE_RESERVED`），在排隊與送 UART 之前就擋下；
  `systemd:x` 之類只是長得像的字串不受影響。
- 其他沒見過的前綴（`codex`、`cli`、`agent`…）維持 agent 行為，不報錯。
- `cmd submit` 的回應與 `cmd status` 的 `command` 記錄帶 `source_class`（`human`／`agent`）供顯示；不能據此判定原始來源是否獲得 human 權限。

#### Bootloader Recovery Lease

當 target 卡在 bootloader（session 處於 `ATTACHED` 狀態，尚未完成 login/ready），agent 可使用 `--allow-attached` 開啟 recovery lease：

```bash
# 1. 確認 session 是否卡在 bootloader
serialwrap session self-test --selector COM0
# 若 result 為 BOOTLOADER 則繼續

# 2. 開啟 recovery lease（最長 120s，受 MAX_RECOVERY_LEASE_S clamp）
serialwrap session interactive-open --selector COM0 --owner agent:recovery \
  --allow-attached --timeout 120

# 3. 送 bootloader 命令（例如 U-Boot boot command）
serialwrap session interactive-send --interactive-id <iid> --data "boot"
serialwrap session interactive-send --interactive-id <iid> --data enter --encoding key

# 4. 觀察畫面
serialwrap session interactive-status --interactive-id <iid>

# 5. 完成後釋放（若 session 已有 human console，會自動恢復）
serialwrap session interactive-close --interactive-id <iid>
```

成功回傳 `recovery_mode: true`。若 session 已有 human interactive lease，daemon 會自動暫停並在 close 後恢復。

**autoboot 倒數窗中斷（#114）**：`--allow-attached` 的授予條件已擴充——除了板子已停在 bootloader prompt（`=> `／`U-Boot> `）外，當 session 為 `ATTACHED`、RX tail 尚未出現 `bootloader_prompts` 命中但命中 boot banner（`Hit any key to stop autoboot` 倒數行／`U-Boot` 版本行，複用 #130 `detect_boot_banner` 單一事實來源）時，也會授予 recovery lease，並在回應多帶 `boot_interrupt: true`。用途：agent 燒壞 fw 後，若板子會 autoboot 載入壞 image，可在倒數窗搶開 lease → 以 `interactive-send` 連打按鍵中斷 autoboot 停在 `=> ` → 再逐字驅動 U-Boot 重燒 fw。此 lease 的 TX **不受** #130 boot quiet window gate（human/lease 送鍵永不 gate），故倒數窗內連打按鍵有效。bootloader prompt 命中的既有路徑回應**不含** `boot_interrupt`（additive、向後相容）。

## 檔案傳輸

內建 `file push` / `file pull` 透過 UART base64 分段傳輸檔案，取代不可靠的 inline base64 / heredoc workaround。

```bash
# 推送本地檔案到 target
serialwrap file push --selector COM0 --local ./probe.sh --remote /tmp/probe.sh

# 從 target 拉取檔案到本地
serialwrap file pull --selector COM0 --remote /etc/config/wireless --local ./wireless.bak
```

傳輸完成後自動進行 md5 校驗。Session 必須處於 `READY` 狀態，target 需有 `md5sum` 及可用的 `base64` 或 OpenSSL 編解碼器。傳輸前以實際輸出驗證工具，優先 `base64`、不可用時 fallback 至 OpenSSL；命令回顯不算工具可用的證據。全部不可用時，push 回 `TARGET_DECODER_MISSING`，pull 回 `TARGET_ENCODER_MISSING`。

已量測 console 行長限制時，可在 profile template 或 target 設定，例如 `max_console_line_chars: 505`。值須為正整數，計算完整命令的 UTF-8 bytes（不含結尾換行），不是字元個數，也不是平台預設。Push 扣除 Base64 膨脹及 shell 開銷後限制要求的 chunk 大小；雙向傳輸也檢查各自的 probe、checksum、move、cleanup 等控制命令。預算容不下必要命令時，在任何 TX 前回 `CONSOLE_LINE_LIMIT_TOO_SMALL`。Template 省略或設 `null` 則不限制既有 chunk 設定（預設 512 raw bytes）；target 省略會繼承 template，明設 `null` 才清除該限制。受影響的板仍須依量測設定，升級不會把所有 prpl console 自動設成 505。

Rust daemon 的 `cmd submit` 也套用同一個上限：命令的 UTF-8 長度超過 session 的 `max_console_line_chars` 時，在入列與任何 TX 之前回 `CMD_TOO_LONG`，`limit` 為該 profile 的值（broker 16 KB 硬上限則是 `limit: 16384`）。沒有這道檢查時，這種命令會被 target 截斷、等不到 prompt 而逾時。未設此欄位的 profile 行為不變。

**適用範圍＝小檔**。`file push` 針對設定檔、腳本、探針這類數十 KB 內的檔案。UART 115200 baud 的原始上限約 11 KB/s，再加上下述 echo-ACK 節流會更低——一顆 81 MB 的 firmware image 即使通道完全穩定也要數小時。只要 DUT 有 SSH／TFTP／HTTP 可達，大檔一律走 SCP／TFTP，serialwrap 只負責控制面（以 `cmd submit` 觸發板端的 `scp`／`tftp`／`wget` 並觀察結果）。大檔用 `file push` 只能是**確認 DUT 無任何網路通道後**的明確 fallback，並在紀錄裡說明原因。

長命令可能超過 console 的輸入上限；#166 已分別確認工具缺失及一塊 prpl 板約 505-byte 的行長限制，增加 timeout 不能修復截斷。`file push` 仍預設走 **echo-ACK 節流**（#161）：chunk 命令行拆成短 slice 逐段送出，每段等板端 echo 回讀確認才續送——換行在**全行確認後**才送出，因此 echo 停滯（`TRANSFER_ECHO_STALL`）時該命令未執行、可安全重試。`--ack-mode {auto,echo,none}` 控制此行為：`auto`（預設）＝bridge 支援即節流；`echo`＝強制節流；`none`＝維持 legacy 整行送出；其餘值一律 `INVALID_ARGS`（RPC 層**與** `push_file()` 模組入口各一道，避免未知模式靜默降級成無保護的整行送出）。取捨：節流犧牲吞吐——1MB push 約 10–17 分鐘；急件且鏈路確認有流控時可用 `--ack-mode none` 走快路徑。單一 slice 的 echo 等待逾時**下限 5s**，實際值依 profile `timeout_s` 推導（`max(profile.timeout_s, 5.0)`，比照 #157 `chunk_timeout_s`）。此值只約束**失敗路徑**的等待上限，echo 正常到達時立即返回、成功路徑吞吐不變；不把加大 timeout 當成 #166 的修法。

`file push`／`file pull` 傳輸中若 session 進入 drain（release、recovery、clear、rebind）、bridge 世代前進或傳輸被取消，傳輸即停止送出並回應（OD-62，比照 BC-03）：本次傳輸尚未有任何 byte 寫入 UART → `FLUSHED_BY_RECOVERY`（session 回 `READY` 後可重送）；已寫出至少 1 byte → `COMMAND_ABORTED_IN_FLIGHT`（勿直接重送，先確認目標狀態；目標端可能殘留部分寫入的 `/tmp/.sw_upload_*`）。`file push` 附 `chunks_sent`／`chunks_total`。回 `COMMAND_ABORTED_IN_FLIGHT` 時與一般命令相同，WAL 另寫一筆 `command_aborted_in_flight` META：`cmd_id` 為該次傳輸的 cmd_id 前綴 `ft-<8hex>`（各子命令 TX 紀錄的 cmd_id 為 `ft-<8hex>-<子命令>`），`confirmed_tx_bytes` 為整段傳輸累計。0.3.2 在這些情境回 `TRANSFER_TIMEOUT`；傳輸中進入 boot quiet 仍回 `AUTOBOOT_QUIET`＋`retry_after_s`。

詳見設計文件：[`docs/design-file-transfer.md`](./docs/design-file-transfer.md)。

## MCU 韌體升級：device handoff

serialwrap 持有 UART 時，外部 flasher（如 `ocp-mcu-upgrade`）無法獨佔 raw device。
先把裝置交出去、燒完再收回：

```bash
serialwrap device release --selector COM0 --source agent:flash --reason "flash CC2674"
# serialwrap 關閉該 UART、清空 console，且不會自動搶回
ocp-mcu-upgrade -d /dev/ttyUSB1 -b 115200 -t 8 -e -s -i fw.bin
serialwrap device attach --selector COM0   # 收回；--force 只略過預檢，不能搶占已識別的外部持有者
```

`serialwrap session self-test --selector COM0` 在 RELEASED 下會回 `external_holder` /
`reclaimable` / `recommended_action`（`wait_external_flash` 或 `device_attach`）。

## MCU 韌體升級：flash 端點 `/dev/ttyMCU`（#55）

相對於 `device release`（把**整個** raw device 交給外部工具、燒完手動收回），flash 端點讓 daemon
**持續 maintain tty**：daemon 仍是 real device 唯一 reader（無 two-reader race），並提供一個
byte-transparent 端點 `/dev/ttyMCU`（預設 `${SERIALWRAP_RUN_DIR}/dev/ttyMCU`，可用
`SERIALWRAP_TTYMCU_PATH` 覆寫）。外部 flasher 開這個端點即可，全程 RAW WAL 留證。

不必記底層是哪個 `/dev/ttyUSBx`（會隨重插/換板漂移）：開端點後 serialwrap 以**非破壞性 sync-probe**
自動認出「BSL 中會回 SBL ACK」的那條線（排除 command_capable console，避免燒到 DUT），認到才把真
flasher 接上去，破壞性的 erase/program 只會到已確認的線。

```bash
# 查支援的 MCU 家族與目前候選（端點本身一律沉默，清單只走 CLI/RPC）
serialwrap mcu patterns
serialwrap mcu status

# 1) 先在 DUT console（serialwrap console session）把 MCU 帶進 BSL（GPIO reset，依板而定）
# 2) host 改用 serialwrap 端點取代原本的 raw /dev/ttyUSBx（端點為 <run-dir>/dev/ttyMCU；
#    RUN_DIR 預設 $XDG_RUNTIME_DIR/serialwrap，可用 SERIALWRAP_TTYMCU_PATH 覆寫）：
ocp-mcu-upgrade -d "$XDG_RUNTIME_DIR/serialwrap/dev/ttyMCU" -b 115200 -t 8 -e -s -i fw.bin
# serialwrap 自動 sync-probe 認線 → bridge → 期望 Return error code : 0x0；燒完該 session 自動恢復 console
```

支援家族可擴充（pattern registry，預設 TI CC2674/CC2652：probe `55 55` → ACK `00 cc`）。
偵測不到 BSL 中的 MCU 時 serialwrap 保持沉默，由 flasher 自身 retry/timeout 處理；燒錄期間該 session
`cmd submit` 回 `FLASHING_BUSY`，其他 COM 不受影響。

> ⚠️ 二進位安全：`/dev/ttyMCU` 的 PTY slave 以 raw 模式建立（無 CR/LF 轉換）。請勿改走一般 console /
> passthrough session 傳 SBL binary——那條路徑會行處理、汙染協定。

## 多 minicom 使用

`serialwrap-minicom`（由 `minicom_router.sh` 物化而來）會：

1. 視需要自動啟動 daemon
2. 視需要對 selector 執行 `session attach`
3. 透過 `session console-attach` 取得專屬 PTY
4. 預設用 minicom 內建 `-C` 記錄一份 `mini_<COM>_<timestamp>.log` 純序列 transcript（預設在 `~/b-log`，可用 `BLOG_DIR` 覆寫）；需要含完整終端畫面的 transcript 可設 `MINICOM_CAPTURE_MODE=script` 改用 `script -qef` 包裹
5. 啟動 `minicom`
6. 結束後自動 `session console-detach`

```bash
# 自動選第一個 READY，否則退而求其次選 ATTACHED session
serialwrap-minicom

# 指定 COM 或 alias
serialwrap-minicom COM1
serialwrap-minicom default+2

# 無 broker 時直接 fallback raw device（僅示意 wrapper 內部 fallback 語意，不要自己手動這樣開）
serialwrap-minicom -D /dev/ttyUSB0
```

重要限制：

- minicom 看到的是透明 RX 視圖。
- **`console-attach` 在 `ATTACHED` 或 `READY` 狀態下，會自動授予第一個 human console raw interactive ownership**，不需手動 `interactive-open`。所有按鍵（包含方向鍵、Tab、ESC 序列）即時透傳到 UART，操作體感與直接 minicom 一致。
- 若 agent 在 human interactive 期間提交命令，daemon 會暫時掛起（suspend）human raw mode → 執行 agent 命令 → 完成後自動恢復（resume）。Human 在 agent 執行期間的按鍵會累積在 deferred buffer，agent 完成後 flush 到 UART。
- 第二個以後的 minicom console 因為 interactive lease 已存在，仍走 line-buffer 模式（broker 提供本地回顯與 backspace 行編輯）。
- **手動登入密碼記錄**：actor 接收時依 session 提示世代分類，writer 保留每筆輸入的單一 job 邊界，只在 WAL 記錄時依 secret 範圍分段。secret 位元組只進不含 payload 的長度 META；同一 chunk 的換行可併入 META 長度，單獨送出的換行可照常記為 TX payload，換行後的一般內容也照常記為 TX payload。raw 輸入可能每鍵一筆 META，line-buffer 通常每個提交行一筆。RX 遮罩窗口在 writer 嘗試寫出第一個 secret byte 前開啟；窗口內非 CR/LF RX bytes 等長換成 `*`，行尾與位元組順序保留。輸入換行寫出後，reader 消費下一個 RX 換行時窗口結束；TX 換行後 5 秒沒有 RX 換行時也會結束，bridge epoch 結束時清除。寫入 would-block 且尚未送出任何 byte 時，DUT 輸出仍會被遮罩。若 reader 在 writer 返回前已消費回顯行尾，窗口會錯過該邊界，最多多遮下一個 RX 行；若密碼回顯前先到一行非回顯輸出，窗口會提早結束，之後的回顯可能以明文發布。提示送達 console 前已輸入的 bytes 無法追溯遮罩；沒有匹配的 `password_regex` 且沒有可辨識 unlock 提示時，輸入仍可能明文記錄。
- bridge rebuild / reattach 時，broker 會盡量保留既有 console PTY 與 human ownership，避免既有 minicom 掛到 stale `/dev/pts/*`。
- **孤兒 console 週期回收（#76）**：daemon 在每次 readiness tick（節流）主動回收「PTY slave 已無外部 reader」的孤兒 console（含死掉的非哨兵 primary；不碰當前 owner 與 agent 命令期間的 suspended owner、不碰內部哨兵 primary），避免 minicom 不乾淨關閉（SIGKILL/crash）後 console 累積拖慢 RX fan-out（卡頓/掉字）。
- **raw ownership 自癒**：若 human console 的 raw ownership 因故掉失但 console 仍連著，daemon 會在 tick 中自動重授（lease-backed、原子授予），不需重開 minicom 即恢復方向鍵/Tab；agent 命令進行中（含 flash）不自癒、不奪權。
- **peer-loss grace**：human lease 不因 `console_has_external_peer` 瞬時 flap 立即被拆——須持續無 peer 超過 grace 窗（預設 3s）才釋放，避免短暫探測競態誤把 raw ownership 拆掉而掉回 line-buffer。
- Broker minicom 的自動 transcript 可用 `MINICOM_CAPTURE_MODE=script|minicom|off` 控制：
  - `script`：使用 `script -qef` 包住 minicom（完整終端 transcript，會含 minicom 自身 UI/顏色），不傳 `-C` 給 minicom。
  - `minicom`（預設）：使用 minicom 內建 `-C`，產生不含 minicom UI 的乾淨序列 log。
  - `off`：關閉自動 transcript，不建立 log、不使用 `script` wrapper，也不自動傳 `-C`。
- Legacy `MINICOM_CAPTURE_WRAPPER=1` 仍等同 `MINICOM_CAPTURE_MODE=script`；若未設定 `MINICOM_CAPTURE_MODE` 且明確設定 `MINICOM_CAPTURE_WRAPPER=0`，仍保留舊版 minicom `-C` 行為。
- 常見 human/minicom 互動式命令（例如 `vi`、`vim`、`top`、`htop`、`less`、`menuconfig`）會自動升級成 human interactive ownership，不再因為等不到 shell prompt 而自動觸發 recover / reboot。
- broker minicom wrapper 現為 `serialwrap-minicom COMx`（取代舊的 `~/.paul_tools/minicom`）；`serialwrap setup` 會自動物化到 `~/.local/bin/serialwrap-minicom`。
- 若直接打 `minicom` 沒有走 broker，先用 `type -a minicom` 檢查目前 shell 是否先命中 `serialwrap-minicom`；若未命中，確認 `~/.local/bin` 已在 PATH（`pipx ensurepath`）。

手動 console 控制範例：

```bash
serialwrap session console-attach --selector COM0 --label human:lab
serialwrap session console-list --selector COM0
serialwrap session interactive-open --selector COM0 --owner human:<client_id>
serialwrap session interactive-close --interactive-id <interactive_id>
serialwrap session console-detach --selector COM0 --client-id <client_id>
```

## 診斷與恢復

### Self-test

```bash
serialwrap session self-test --selector COM0
```

Self-test 是可選的當下診斷，不會替下一個 RPC 保留 session 操作權。忙碌回應
（`SESSION_BUSY` 或 `SESSION_INTERACTIVE_BUSY`）代表**未探測**，不代表故障：不送 probe、
不更新 `last_probe_at`，也不確認 READY。等待前景工作或 background capture 結束；
也可依既有規則提交下一個命令，讓 capture 結束。Rust 實際執行 probe 時會回傳
`probe_evidence` 四個布林值：`tx_complete`、`execution_marker`、`probe_rc_zero`、
`prompt_after_marker`。只有四項全真且 op、連線 epoch、證據世代仍有效，才可確認 READY；
prompt 必須出現在執行標記之後。詳見 [Self-test 行為](docs/self-test.md)，包括 POSIX shell
相容限制。

常見 `classification`：

- `OK`
- `SESSION_BUSY`／`SESSION_INTERACTIVE_BUSY`（BC-13）：忙碌時未探測，等待即可；不要因此 recover。
- `DEVICE_MISSING`
- `DEVICE_REBOUND_REQUIRED`
- `BRIDGE_DOWN`
- `VTTY_STALE`
- `TARGET_UNRESPONSIVE`
- `SESSION_RECOVERING`
- `LOGIN_REQUIRED`：bridge 已掛，看到 `login:` prompt，但無 `pending_auto_login`，等待 human 手動登入
- `ATTACHED_NOT_READY`：bridge 已掛，但 prompt probe 失敗（如 boot log 中、前景程式仍在跑）
- `REBOOTING`：agent 已送出 reboot 類指令，正在等待 target 重開機完畢後自動 relogin
- `HUMAN_INTERACTIVE_ACTIVE`：human console 目前握有 interactive ownership，不適合 agent 干預
- `PASSTHROUGH`：platform 設為 passthrough，session 停在 ATTACHED（零 TX），適合透明 bridge 模式；連續 30 秒無 RX 後升 `READY`（SC-35）。READY 後的 passthrough 仍分類為 `PASSTHROUGH`，`recommended_action: none`，不 probe、無 `probe_ok`
- `AUTOBOOT_QUIET`（#130）：session 名義上是 `READY`，但已進入 boot quiet window（自發重開機的過渡態），不送 nonce probe；等它自己解除或過期，勿反覆呼叫。#139 起同一字串也作為 `cmd submit`／`file push`／`file pull` 在此過渡態的**可重試 `error_code`**——即時拒絕、零 UART 副作用（bytes 不落入 autoboot 倒數窗），session 重新確認 `READY` 後重送即可。#162 起 gate 的解除**綁 READY 再確認**（nonce probe；probe 的 `\n` 順帶消耗 askconsole 啟用 banner）：quiet 過期或 RX prompt 解除都不再直接放行 agent 命令，過渡態可由 `session list` 的 `ready_reconfirm_pending` 欄位觀測；pending-only（quiet 已過期）拒絕的 `retry_after_s` 固定 `5.0`
- `READY_UNCONFIRMED`（#162 有界化）：READY 再確認逾 `READY_RECONFIRM_MAX_S`（300s）或 `READY_RECONFIRM_MAX_ATTEMPTS`（5 次）仍未成功的**不可重試**終態——不帶 `retry_after_s`、帶 `recommended_action: "self_test"`。收到此碼請**停止重試**，改 `session self-test` 取分類（多半會是 `BOOTLOADER`）再以 `interactive-open --allow-attached` 處理
- `BOOTLOADER_STUCK`（#162）：readiness probe 失敗且 RX tail 尾行命中 bootloader prompt 的 `last_error`；`self-test`／`recover` 據此回 `classification: "BOOTLOADER"` ＋ `recommended_action: "recover_interactive"`
- `RX_FLOOD`（#153）：console 正被大量輸出灌爆（`rx_bytes_last_10s` 超閾 ≥20000B/10s），probe 被洪水淹沒——**不是 target 死了**。`recommended_action=wait`：等排空（daemon 於 RX 閒置 3s 後自動重探升 `READY`），勿 recover/重建 session

### 帳密解析終態 `CREDENTIALS_UNRESOLVED`（#140）

當 profile **宣告了帳密來源**（`user_env`／`pass_env`／`env_file` 任一）但解析為空——`env_file` 缺失／不可讀／缺 key，且 `os.environ` 也沒補齊——daemon **不再**對 `Login:`／`Password:` 送空字串、陷入靜默的 `Login incorrect` 迴圈。改為：session 進入終態 `last_error=CREDENTIALS_UNRESOLVED`（與「板子只是尚未手動登入」的 `LOGIN_REQUIRED` 明確區分）、**不自動重探**，並輸出一次性 log + WAL 警告，內含 **env_file 實際解析的絕對路徑**與原因（`env_file_missing`／`env_file_unreadable`／`key_absent`），**絕不含帳密值**。未宣告帳密來源（passwordless／auto-login）者行為完全不變。

Rust 0.5.1 對 `console_unlock_env` 缺值有一項限定例外：若目前 shell prompt 已可見，手動 attach/recover 會被動等待 RX 靜默、重驗 prompt，再沿用既有 nonce READY 驗證，不送 secret。沒有目前 prompt 時仍維持 `CREDENTIALS_UNRESOLVED`、零 TX，不送空行，後續 RX 也不會自動重探；若需要 Enter 喚出 prompt，先由 human console 送 Enter，再手動 attach/recover。Python 0.4.x 行為不變。

**關鍵排查點——帳密檔要放哪**：profile YAML 內的**相對** `env_file` 是**相對 daemon 的 profile-dir** 解析，**不是**你的 XDG `~/.config/serialwrap/profiles/`。systemd-system 安裝的 profile-dir 為 `/etc/serialwrap/profiles/`；pipx/XDG 安裝才是 `~/.config/serialwrap/profiles/`。警告訊息印出的絕對路徑就是 daemon 實際查找的位置——把帳密檔放到那裡。**恢復**：把帳密補到正確路徑後，手動 `serialwrap session attach`（或 `session recover`）重新解析即可；daemon 重啟後也會重讀 `env_file`。此為明確終態、不會自動重試（避免反覆送空帳密），故補帳密後**必須**手動 attach/recover 或重啟 daemon 才會重試。

### FAQ：開機窗連不到、minicom 顯示 broker not ready

若 `session attach` 剛好撞上 DUT 開機窗，target 仍在噴 boot log 或 prompt 尚未出現，session 可能暫時停在非 `READY`：

> **`session attach`／`session recover` 回傳契約（SC-34）**：command-capable session 的 attach 未能達 `READY`，一般拒絕分支固定回 `error_code=SESSION_NOT_READY`，並在頂層附 `last_error`、`last_error_detail`（可為 null）；`FLASHING` 與 `RECOVERING` 仍分別回 `FLASHING_BUSY`、`SESSION_RECOVERING`。recover 的 REPROBE 未恢復時回 `ok:true`、`recovering:false`、`action=REPROBE`、`recovered:false`、`error_code=SESSION_NOT_READY`，並附相同的頂層診斷欄位。依 `last_error` 判斷下一步：終態值（如 `CREDENTIALS_UNRESOLVED`、`BOOTLOADER_STUCK`）依 Session last_error 處置，不可盲目重試；暫時的 prompt／開機窗失敗則先查看 session 狀態及自動重探進度。CLI 對 attach 失敗仍以 exit code `2` 回報；`ok:true` 的 passthrough、`READY`、`ATTACHING`、`RELEASED` 等情形維持原行為。

Rust 0.5.1 另有一種精確的 DETACHED 自動接回條件：裝置仍在 manager 清單中，且 `last_error` 完整等於 `ATTACH_FAILED:FileNotFoundError`。原始開埠失敗後最多再重試 10 次，沿用 session 共用的 `reprobe_attempts`、`next_reprobe_at`、`reprobe_exhausted` 與 2／4／8／15 秒退避；這不是硬性恢復期限。quiet、RX idle、release、boot evidence 與關閉／交接屏障仍有效，遭 guard 延後不會消耗次數。PermissionError、DeviceHeldError、一般 OSError 及其他近似錯誤不符合資格。耗盡後保留錯誤與 exhausted，請人工執行 `session attach` 或 `session recover`；有效人工 attach／recover／device.attach 與成功進入 READY 會重置共用預算。Python 0.4.x 凍結基線不變。
>
> **stderr 一行具體錯誤的完整形狀（#172）**：`serialwrap: {method 或 context} failed: {error_code}[: {message}][（hint: ...)]`——`error_code` 一定露出，`message`／`hint` 有值才追加在後。修正前 `_run_rpc` 有 `error_code` 時會把 `message` 短路丟掉（`SOCKET_ERROR` 的 `message` 正是 `str(OSError)`，是分辨 socket 路徑算錯／daemon 已死／權限不符的關鍵資訊），且 `daemon start`／`daemon stop`／`event`／`remote`／`setup`／`service` 等非 RPC 錯誤出口原本 exit 非零時 stderr 全空。只讀 stderr 的呼叫端（如 testpilot）現在能拿到完整原因，不再是冒號後空白的字面。

```bash
serialwrap session self-test --selector COM0
serialwrap session list
```

判讀方式：

1. `ATTACHED_NOT_READY` 且 `last_error=PROMPT_UNAVAILABLE` / `PROMPT_TIMEOUT`：bridge 還在，通常是 prompt 尚未可用；daemon 會在 RX 閒置後依 `reprobe_attempts` / `next_reprobe_at` 做有界自動重探，成功後回 `READY`。
2. `BRIDGE_DOWN` 且 session 為 `DETACHED`、`last_error` 為 `*_PROMPT_TIMEOUT`：裝置仍在位時 daemon 會重新走 attach/probe 路徑。
3. `last_error=RX_FLOOD`（#153）：console 正被灌爆（session 的 `rx_bytes_last_10s` ≥20000）——**等排空、勿重建**。洪水停止、RX 閒置 3s 後 daemon 自動重探升 `READY`；以 `session list` 的 `rx_bytes_last_10s`／`rx_rate_bps` 觀測排空進度。
4. `last_error=TRANSPORT_STALL`（#150）：TX 通、RX 凍（`last_rx_age_s` ≥30s 且 probe 全程連 echo 都無）——見下方「Transport stall 判讀與復原」，serialwrap 無法自復，需 host 層 USB re-enumeration。
5. `transport_health.status=stall_suspected`（Rust BC-21／issue 267）：沒有較高優先分類時，self-test 回 `TRANSPORT_STALL`／`check_host_transport`，但 `CREDENTIALS_UNRESOLVED` 等原終態不被覆寫；這只表示疑似，未收集 kernel 佐證。
6. `reprobe_exhausted=true` 或等待過久仍未 READY：手動執行 `serialwrap session recover --selector COM0`（必要時加 `--force`）。
7. `last_error=ATTACH_FAILED:FileNotFoundError`：Rust 0.5.1 只在 session 為 DETACHED 且裝置仍在清單中時自動重試；查看三個 reprobe 欄位。其他 `ATTACH_FAILED` 類別不會因本項自動重試，耗盡後請手動 attach／recover。

`minicom_router.sh` 在偵測到這類狀態時會提示「DUT 可能仍在開機、serialwrap 正在自動重探」；若希望它阻塞等待 READY 後再開 minicom，可設 `MINICOM_WAIT_READY=1`。

### Transport stall（USB/usbip RX 凍結）判讀與復原（#150）

WSL2＋usbip 環境偶發 USB read-endpoint stall：**TX 正常、RX 完全凍結**——human console 打字無回應、probe 送得出去但連 echo 都收不到，host `dmesg` 常見 `urb stopped: -32`。過去這被折疊進 `PROMPT_UNAVAILABLE`，誤導 operator 去 power-cycle DUT 或反覆 recover。現在：

- **分類**：probe 失敗＋probe 全程零 raw RX＋該 session 曾有 RX 且 `last_rx_age_s` ≥30s → `last_error=TRANSPORT_STALL`，`last_error_detail` 附可複製的復原指令；daemon 另輸出一次性 log 與 WAL META（`transport_stall_suspected`）。
- **觀測**：`session list`／`session activity` 的 `last_rx_age_s`（RX 年齡）與 `last_tx_age_s`（TX 年齡）可直接看出「TX 新鮮、RX 陳舊」的單邊凍結特徵（`idle_for_ms` 取兩者較新值、看不出）。
- **復原 SOP**（serialwrap 的 recover／release+attach 都救不了，需 host 層 USB re-enumeration）：
  1. 先 `dmesg | tail` 佐證（`urb stopped: -32`／usbip 錯誤）——**排除 DUT 斷電/當機**（同樣會零 RX）。
  2. authorized toggle 重新枚舉：`sudo sh -c 'echo 0 > /sys/bus/usb/devices/<busid>/authorized; echo 1 > /sys/bus/usb/devices/<busid>/authorized'`（busid 見 `last_error_detail`）。
  3. usbip 環境亦可在 Windows 側 `usbipd detach`／`usbipd attach` 重掛。
  4. 裝置重新枚舉後 daemon 自動 re-attach；必要時 `serialwrap session attach --selector COM0`。
- **誤判自癒**：TRANSPORT_STALL 不喪失自動重探資格——RX 一恢復，下一輪 probe 見到 echo 即回原分類或升 `READY`。
- **Rust 0.5.1 的 Rust-only 差異（BC-11）**：自 attach 起無 RX 歷史、真正 probe 已送出且失敗、probe 前後 raw RX 計數皆為零時，`last_error` 維持 `PROMPT_UNAVAILABLE`，`last_error_detail` 提供收發方向、共地、DUT 電源與 console 埠、鮑率及 host USB 檢查提示。零 RX 本身不能判定原因；host 寫入完成也不代表 DUT 已收到。取消或 TX 拒絕不附提示。Python 0.4.x 基線的 `last_error_detail` 維持 `null`。

Rust 0.5.1 另提供**不依賴 probe 的被動診斷（BC-21）**，避免帳密終態遮蔽長時間 RX 停流：

- 有效非 passthrough `ATTACHED`／`READY` bridge 在目前世代曾收到非空原始 RX，靜默滿 60 秒時，session 的條件式欄位 `transport_health` 出現 `status=rx_quiet`。
- `stall_suspected` 另要求一個獨立條件：既有 TX 真正完成 `Completed(n>0)`、結果不是 unknown、寫入期間 reader 沒讀到 RX，且完成觀測後再經 10 秒仍無 RX。60 秒 RX 靜默與 10 秒 TX 觀測窗互相獨立，TX 可先於 60 秒門檻完成。Rejected、NotSubmitted、unknown 不建立 witness；持續 TX 不延後第一筆未獲 RX 的期限。
- 單純 `rx_quiet` 只加標記，不把 self-test 改成 STALL。只有安全、busy、quiet、passthrough、LOGIN_REQUIRED、REBOOTING、BOOTLOADER、RX_FLOOD 等較高優先分類都未成立時，`session.self_test` 才回 `ok=true`、`classification=TRANSPORT_STALL`、`recommended_action=check_host_transport`，頂層與巢狀 session 帶同一診斷物件，不帶 `probe_ok`；判讀期間不主動送任何 bytes。
- `corroboration=not_collected` 固定表示「僅疑似」；DUT 斷電、當機或程式停止回覆同樣可能造成這組觀測。Rust 不收集 kernel 日誌，也不宣稱已證實 USB STALL。
- 有可信 busid 時，hint 才附該裝置的 Linux 人工重新列舉指引；Windows 提供裝置／USB 連線檢查，不輸出 Linux `/sys` 指令。
- RX 恢復、bridge 世代更換或離開有效 `ATTACHED`／`READY` 監測範圍即清除診斷；重新進入後從新證據累積。原本的 `last_error`（含 `CREDENTIALS_UNRESOLVED`）、detail、reprobe 資料及 state.json 不受影響。該欄位缺席也不代表 transport 已通過健康驗證。

### 同機多開（two-reader）偵測（#101）

同機同時跑多個 `serialwrapd`（不同 socket / 監管模式，例如 systemd-user 與 systemd-system 並存）會造成 two-reader——兩個 daemon 同時讀同一條 UART、靜默掉字。`SingletonLock` 是 per-`(lock_path, socket_path)` 的 flock，擋不到不同 socket 的第二個 daemon。serialwrap 以**純被動、on-demand 偵測 + 回報**（不終止任何 daemon、不退讓、無背景週期掃描）暴露此情況，兩個 surface：

```bash
serialwrap doctor          # single_daemon 檢查項
serialwrap daemon status   # multi_open / foreign_holders 欄位
```

- **`serialwrap doctor`**：新增 `single_daemon` 檢查項，掃 `/proc` 找 `serialwrapd` 程序；多開時 `ok=false`、`detail` 列出在跑的 daemon 數、`fix` 指引「停掉多餘 daemon（`serialwrap service stop`；並檢查 systemd-user 與 system 是否同時在跑）」。doctor 為獨立程序、不碰 socket。
- **`serialwrap daemon status`**：回應加三個欄位：
  - `multi_open`（bool）：是否偵測到一個以上 `serialwrapd`。
  - `foreign_holders`：known holder 的值為 PID；holder 掃描不完整時值為物件 `{"device": tty_real_path, "holder_unknown": true}`，若同時找到 PID 則另含 `pids` 陣列。
  - `multi_open_detail`：`{"daemons": [{"pid": N, "socket": "<path>" | null}, ...], "holders_status": "ok" | "permission" | "unknown"}`。`holders_status` 在跨 uid 讀不到 `/proc/<pid>/fd` 時降級為 `permission`（仍確認另有 daemon 存在，但無法判定持有哪條 tty）；procfs 不可用時為 `unknown`。`socket`（#173）是從各 daemon 的 `--socket` 引數擷取的值，讀不到時為 `null`。

#### 自訂安裝路徑與 config.yaml 同步（#173）

`serialwrapd` 啟動成功後一律把有效 bind endpoint 寫回 `config.yaml::socket_path`（POSIX／Windows 皆同）；任何未帶 `--socket`/`--endpoint` 的 client 都靠這個欄位發現 daemon 實際在哪。**若你的部署 wrapper 用環境變數（如 `SERIALWRAP_STATE_DIR`）把 socket 搬離 XDG 預設路徑，不需要再手動同步——daemon 自己會把實際生效的路徑寫進 `config.yaml`**。唯一要注意的是：不同的 wrapper／呼叫方之間 `SERIALWRAP_CONFIG_DIR`（或 `XDG_CONFIG_HOME`）必須解析到同一份 `config.yaml`，否則各自讀寫互不相干的檔案，等同沒有同步。

兩個防線可提早抓到落差：

- `serialwrap doctor` 的 `endpoint_reachable` 檢查：無 `serialwrapd` 行程在跑時為 advisory ok（on-demand 模式尚未啟動不是異常）；有行程在跑但本 client 解析到的 endpoint 連不上時判定 `not ok`，`detail` 同時列出本 client 解析到的路徑（含來源：`config.yaml` 或平台預設）與實際執行中 daemon 綁定的路徑。
- `serialwrap daemon start` 的 on-demand spawn 防線：spawn 新 daemon 前先掃 `/proc`，若已有 `serialwrapd` 綁在與本次目標不同的 socket，預設拒絕（`error_code=DAEMON_ALREADY_RUNNING_ELSEWHERE`），避免同一批裝置被兩個 daemon 同時開啟（two-reader）；確認要另起一個獨立 daemon 才加 `--force-spawn`。同一個 socket 的既有冪等探測（已有健康 daemon 時 no-op）不受影響。

### 自動登入／readiness 失敗後的人工 console（Rust 0.5.1／BC-20）

初次 attach 遇到核准的登入／readiness 錯誤，且 bridge 仍有效時，Rust 0.5.1 會保留原 bridge 並停在 `ATTACHED`；`last_error`／`last_error_detail` 保留診斷，RX 仍會經 broker 傳到 console。這只表示 bridge 尚可供人工介入，不代表 UART transport 健康或 session 已 `READY`。可先用 `serialwrap session console-attach --selector COM0` 手動登入，再以**非 force** 的 `serialwrap session recover --selector COM0` 重新驗證；只有設定的 nonce 與 prompt 都成功後才會進入 `READY`。等待期間 agent 命令仍回 `SESSION_NOT_READY` 且零 TX。重探沿用既有資格、human-active 閒置窗、退避與共同預算；帳密終態錯誤不因此新增自動重試。開埠／UART I/O 失敗、拔除、未知失敗與例外仍走既有停止流程；Python 0.4.x baseline 不變。詳細錯誤分類與操作見[登入失敗後的 console recovery](docs/login-failure-console-recovery.md)。

### Recover

```bash
serialwrap session recover --selector COM0
```

recover 行為分成三種：

1. `ATTACHED` 且 bridge 仍存活：先直接 re-probe 現有 bridge，成功就回 `READY`
2. `READY`：依 profile 的 `timeout_recovery_keys` 順序送鍵（預設只有 `Ctrl-C`；`[]` 不送鍵）
3. bridge 已不存在但裝置還在：直接 reattach

若清單內的鍵救不回 prompt，session 會降級成 `ATTACHED`，保留 bridge 與 console，交由 human/minicom 接手。進入 recovery 時 deferred human 輸入一律失效。

recovery 把 session 降出 `READY`（或 session 重新 attach）時，佇列中**尚未啟動**的命令會以 `status=error`、`error_code: FLUSHED_BY_RECOVERY` 終結（#128）。此類命令**從未送進 UART**——client 收到即代表未執行，應於 session 回 `READY` 後重送；正在執行中（in-flight）的命令不受影響，仍由 worker 以真實結果終結。flush 同時立即釋放 per-session pending 額度，stale 佇列記錄不再永久佔額度、把 session 卡死在 `SESSION_QUEUE_FULL` 直到 daemon 重啟。

所有 detach 類路徑（含 recovery、`session clear`、device release、rebind、熱拔、re-attach）皆以 `FLUSHED_BY_RECOVERY` 終結未啟動命令；daemon shutdown 則用 `FLUSHED_BY_SHUTDOWN`。Rust 0.5.1 起，排隊中、未送出的命令可在 `READY` 後重送；停機時在途的 `self_test`、`recover`、`interactive open`／`send` 也可能回此碼，bytes 可能已送出，須先確認副作用，不得只憑此碼自動重送（BC-06）。

只有 **agent 明確送出 reboot 類指令** 時，daemon 才會進入 `RECOVERING`，並在 target 回來後自動重新 login / 回到 `READY`。

### Timeout 語意（#123）

呼叫端必須自行處理 RPC timeout——CLI 回 `TIMEOUT` 只代表「CLI 不再等待」，daemon 端操作可能仍在執行、稍後成功。`session attach`／`session recover`／`session self-test`／`session console-attach`／`device release`／`device attach`／`session clear`／`session bind` 都會在 daemon 端阻塞（`session console-attach` 的 recover 升級分支可同步跑數十秒）：未指定 `--timeout` 時，CLI 對這八個方法自動採固定 45 秒 floor，而非一般方法的預設 5 秒。顯式指定 `--timeout` 時一律照用。

floor 誠實說明：CLI 完全無從得知 daemon 端 profile 的 `timeout_s`（部分平台如 `bcm` 常設 15 秒以上、且可能多階段 login/ready probe）——真正拉長 daemon 端執行時間的其實是這個值，45 秒只是一個寬鬆常數，不是依任何單次呼叫的參數精算出來的上界。（初版曾試著讓 floor 隨 CLI 端 `recover_timeout_s`／`probe_timeout_s` 縮放，但 daemon 端對這兩個參數皆有 2 秒 cap、超過就無作用，該推導已撤回。）若操作仍逾時，可用下方 `TIMEOUT` 錯誤附帶的 `daemon_reachable`／`daemon_busy` 欄位與 `session list` 確認 daemon 是否仍在執行。

`TIMEOUT` 錯誤 JSON 現在附帶 `daemon_reachable`（以新連線做 1 秒 `health.ping` 探測），可達時再附 `daemon_busy` 上下文（`health.status` 的 `commands`／`sessions` 計數），供呼叫端分辨「device 斷線／daemon 死亡」與「daemon 忙碌、長操作仍在跑」：

```json
{"daemon_busy":{"commands":3,"sessions":2},"daemon_reachable":true,"error_code":"TIMEOUT","ok":false}
```

`--retries N`（預設 0，行為不變）僅對**冪等唯讀方法白名單**（`session list`、`health.*`、`device list` 等查詢類）在 `TIMEOUT`／連線失敗／`EMPTY_RESPONSE` 時做指數退避重試（0.5s 起、每次 ×2、單次 delay 上限 5s）；寫入類方法（attach／recover／submit…）絕不自動重送——CLI 逾時當下 daemon 可能仍在執行，重送會重複動作。白名單呼叫最壞總耗時約為 `(retries+1) × timeout_s + 退避總和（已個別夾在 5s）`。

### U-Boot autoboot 保護（boot quiet window，#130）

DUT 重開機時，U-Boot 的「`Hit any key to stop autoboot`」倒數窗只要收到任何 byte 就會中斷開機、把板子卡在 bootloader prompt（`=> `）。舊版 daemon 的自動 probe（reboot recovery / readiness reprobe 送的 `\n`）必然落入這個視窗，session 從此回不到 `READY`。daemon 現在**內建 boot quiet window 保護**，呼叫端不需做任何事：

- **觸發**：
  1. agent 送出 reboot 類指令**當下**即進入 quiet window（不等 banner——真板從 shutdown 訊息到 banner 可能間隔數秒，且 U-Boot 可能吃到 banner 前緩衝的 bytes）；
  2. RX 看到 boot banner（`U-Boot` 版本行、`Hit any key to stop autoboot` 倒數行）——涵蓋 **DUT 自行重開／斷電重開**的非計畫性情境。
- **效果**：視窗內（預設 180s，`BOOT_QUIET_WINDOW_S`；實測目標板完整開機約 150s + 裕度）**gate 所有 `source=system` 的自動 probe TX**——reboot recovery 迴圈、readiness reprobe、attach probe（`attach_session` 的 ATTACHED 分支與 `recover_session` 的 ATTACHED 分支重探共用同一個 probe 入口，於此單點一起 gate）、命令逾時後的 CTRL_C/CTRL_D 強制按鍵、`session self-test` READY 分支的驗證執行 probe（回報 `AUTOBOOT_QUIET` 分類）全部改為純被動等 RX。`session list` 的 `boot_quiet_remaining_s` 欄位可觀測剩餘秒數。CTRL_C/CTRL_D 迴圈的 gate 是**逐 byte 重驗**的（兩個 byte 間隔最長 2s，恰好落在 autoboot 3s 倒數窗內，只在迴圈外評估一次會讓第二個 byte 打斷開機）；banner 偵測的比對窗為「舊 rolling tail 尾段＋**整個** RX chunk」，不截掉大 chunk 的開頭（實機 345/354 字元的 banner chunk 曾因截頭漏判）。
- **解除**：RX 匹配該 session 的 `login_regex` / `prompt_regex`，或 profile 選配的 `boot_done_regex`（開機完成訊號）**即刻解除**，recovery 立即恢復探測、自動回 `READY`；否則 180s 過期自動解除。出貨 `prpl-template` 把 `boot_done_regex` 設為 askconsole 的「`Please press Enter to activate this console`」——它不匹配前兩者，未設時只能等過期（實測 askconsole 在 U-Boot banner 後約 18s 出現，READY 卻要等滿 180s）。例外：若命中的尾行本身就是該 session 的 `bootloader_prompts`（如 U-Boot 自己的 `=> `），**不**視為開機完成、window 續留——避免寬鬆撰寫的 `prompt_regex`（如 `[>#]\s*$`）誤配 bootloader 自身 prompt，在板子仍卡在 bootloader 的最危險時刻誤解除。（#162：解除／過期只結束 **TX 靜默**維度；agent 顯式命令 gate 的解除另綁 READY 再確認，見下一點。）
- **絕不 gate**：human console bytes、interactive lease TX。與 #114「刻意進 bootloader」的需求相容——human/lease 送鍵永遠放行。
- **agent 顯式命令（#139 雙層 gate；#162 解除改綁 READY 再確認）**：本欄位仍**不會**降級 `session.state`，但 agent 顯式命令（`cmd submit`／`file push`／`file pull`）在「quiet 已 arm 且 session 尚未重新確認 `READY`」的過渡態（疑似板卡自發重開機、state 名義上停 `READY`）被 **`AUTOBOOT_QUIET`**（可重試）拒絕——submit-time 即時回錯（附 `retry_after_s`、不產生 cmd_id）、execute-time 第二層堵 queue race（`cmd status` 終態可觀測）；兩層皆零 UART 副作用（舊行為：bytes 落入 autoboot 倒數窗、10s 後以 `PROMPT_TIMEOUT` 吞掉）。**#162 起清空判定＝READY 再確認（nonce probe）**：任一 READY 確認點（attach probe／reboot recovery／self-test 的完整執行證據成立）落定才解除——**`reboot` 命令後 2s 內的 prompt 回顯不算確認點**（prpl/OpenWrt 的 `reboot` 非同步，shell 毫秒內就重印 prompt 但板子確實在重開，把它當 READY 實證會讓下一個 agent 命令落進正在 shutdown 的系統、逾時升級成 CTRL-C/CTRL-D 打在 autoboot 上）；quiet **過期或 RX prompt 解除不再直接放行**——prpl/OpenWrt askconsole 會停在「`Please press Enter to activate this console`」，既不匹配 `login_regex` 也不匹配 `prompt_regex`，若過期即放行，第一個 agent 命令的 `\n` 會觸發啟用、命令被 askfirst 吞掉、stdout 吃到啟用 banner（#162 根因）。quiet 結束後 reprobe 引擎會在 RX 靜默後自動補一輪確認 probe（`\n`＋nonce，**順帶消耗 askconsole 啟用 banner**），確認後 agent 命令永遠放行。過渡態可由 `session list` 的 `ready_reconfirm_pending` 欄位觀測；pending-only（quiet 已過期）拒絕的 `retry_after_s` 固定 `5.0`。**pending 有上限**（`READY_RECONFIRM_MAX_S`＝300s／`READY_RECONFIRM_MAX_ATTEMPTS`＝5，剩餘秒數見 `ready_reconfirm_remaining_s`）：逾越後四個 gate 一律改回**不可重試**的 `READY_UNCONFIRMED`（不帶 `retry_after_s`、帶 `recommended_action: "self_test"`，`ready_reconfirm_failed` 為 `true`）——避免呼叫端在一個永遠不可能成功的「可重試」錯誤上無界重試。刻意進 bootloader 請走 `interactive-open --allow-attached`（#114，不受 gate）。
- 若板子仍卡在 bootloader（例如 human 手動打斷倒數），`prpl-template` 已補上 `bootloader_prompts`（`=> `、`U-Boot> `），可直接用 `interactive-open --allow-attached` 開 recovery lease 打 `boot` 脫困，不必再走 `device release` + 外部工具的迂迴流程。線上 `profiles/*.yaml` 若是舊版物化結果而缺此欄位（配置漂移），偵測會退回 `UBOOT_FALLBACK_PROMPTS`（`=> `／`U-Boot> `／`CFE> `）而非整條 no-op；漂移本身由 `serialwrap doctor` 的 advisory 檢查 `profile_bootloader_prompts` 指出。
- **卡 bootloader 的可診斷終態（#162）**：readiness probe 失敗且 RX tail 尾行命中 bootloader prompt 時，session 的 `last_error` 改為 `BOOTLOADER_STUCK`、停止無效重探，`session self-test` 與 `session recover` 回 `classification: "BOOTLOADER"` ＋ `recommended_action: "recover_interactive"`——取代舊版「第 10 次靜默 exhausted、state/last_error 不變、不發事件」的無資訊放棄。

## 日誌與輸出

CLI 端 RPC 診斷可用 `serialwrap -v session list`（`-vv` 選 DEBUG），未帶 verbosity
旗標時也可設 `SERIALWRAP_LOG_LEVEL=INFO`。專用 stderr trace 記錄 endpoint 來源、
method、耗時、最後主請求的 errno 與既有 retry 次數；stdout JSON 與預設安靜輸出不變。
Unix path 與非 loopback TCP endpoint 以雜湊表示，trace 不含命令、參數、回應內文或
UART payload；既有錯誤訊息未改，仍可能包含路徑。開啟 trace 不增加 RPC、probe 或
retry，也不等於 daemon 檔案日誌。詳見 [CLI trace 契約](docs/refine/198-cli-trace-delivery.md)。

| 檔案 | 說明 |
|------|------|
| 預設 `~/.local/state/serialwrap/wal/raw.wal.ndjson`（XDG state home，可由環境變數或 `config.yaml` 的 `wal_dir` 覆寫；舊版為 `/tmp/serialwrap/wal/`） | 權威事件記錄，保留 `seq/cmd_id/source/crc32/...` |
| 預設 `~/.local/state/serialwrap/wal/raw.mirror.log` | 可讀文字鏡像，接近 console payload |
| 預設 `~/.local/state/serialwrap/state.json`（可由 `SERIALWRAP_STATE_DIR` 覆寫；舊版為 `/tmp/serialwrap/state.json`） | alias 與 binding 持久化 |
| Agent log `~/b-log/{COM}_{YYMMDD}-{HHMMSS}.log` | Agent 觸發式 per-session 日誌，純文字 RX 內容 |

`~/b-log` **不是** WAL——它只存放 agent 觸發式的 on-demand session capture。權威
WAL 目錄依「daemon 環境的 `SERIALWRAP_WAL_DIR` > `config.yaml` 頂層
`wal_dir` > 預設 `<state_dir>/wal`」解析。config 的相對路徑以實際讀取的
`config.yaml` 所在目錄為基準，並支援 `~`。前景、on-demand、systemd-user、
systemd-system 與 Windows 工作排程都使用同一套規則；若要所有監管模式固定
落在同一路徑，請在 `config.yaml` 設 `wal_dir: ~/wal-archive` 或絕對路徑。
daemon 將 system fallback 複製成新的 user config 時，會在複製當下依 system
config 所在目錄解析相對 `wal_dir`，並把絕對路徑寫入複本；`~` 會於複製時展開，
原本的絕對路徑維持不變。Windows 磁碟機相對值依該磁碟的原生目前目錄解析，複製時
也會固化為完整絕對路徑。使用者之後輸入的相對路徑，則以目前 config 所在目錄為基準。
`setup`、`supervision-mode set`、更新與 rollback 會保留這個鍵。要確認 live
daemon 實際在用的路徑，請跑 `serialwrap daemon status`（`wal_path`／
`mirror_path` 欄位）或 `serialwrap doctor`（`wal_dir` 比對檢查）。

每次自動登入密碼或 console unlock secret 送出前，reader 會啟用內容遮罩。RX 中完整符合 secret 的位元組序列會在 WAL 與下游 RX 出口前換成等長 `*`。仍可能是 secret 開頭的尾段會先扣住，不發布也不作為 prompt 候選；後續位元組證明不匹配時才原樣放行，不會因逾時放行。登入流程結束時若仍有未決前綴，會以 `*` 釋出；首次完整命中後停止遮罩。若 secret 等於 prompt，或 secret 以 prompt 開頭而 DUT 不回顯，prompt 可能被遮罩或扣住並回既有的 prompt timeout。自動登入 secret TX 只記不含 payload 的長度 META。

手動密碼依 session 提示世代在 actor 接收時分類一次；writer 保留每筆輸入的單一 job 邊界，只在 WAL 記錄時依 secret 範圍分段。secret 位元組只進不含 payload 的長度 META；同一 chunk 的換行可併入 META 長度，單獨送出的換行可照常記為 TX payload，換行後的一般內容也照常記為 TX payload。raw 輸入可能每鍵一筆 META，line-buffer 通常每個提交行一筆。手動 RX 遮罩窗口在 writer 嘗試寫出第一個 secret byte 前開啟；窗口內非 CR/LF RX bytes 等長換成 `*`，輸入換行寫出後在 reader 消費下一個 RX 換行時結束，或在 TX 換行後 5 秒結束，bridge epoch 結束也會清除。若 reader 在 writer 返回前已消費回顯行尾，最多多遮下一個 RX 行；若密碼回顯前先到非回顯輸出，窗口可能提早結束；提示送達前已輸入的 bytes 無法追溯遮罩。沒有匹配的 `password_regex` 或可辨識 unlock prompt 時，輸入無法分類為 secret。
在 shell（例如 `.bashrc`）匯出的 `SERIALWRAP_WAL_DIR` 只對從該 shell 啟動的行程有效；systemd 託管的 daemon 不會繼承它，而是使用 daemon 自己環境中的 `SERIALWRAP_WAL_DIR`、config 的 `wal_dir` 與預設路徑解析結果。要確認 live daemon 使用的路徑，請跑 `serialwrap daemon status`（`wal_path`／`mirror_path` 欄位）或 `serialwrap doctor`（`wal_dir` 比對檢查）。

### Agent 日誌 (log start/stop)

Agent 可對特定 COM port 啟停日誌：

```bash
serialwrap session log-start --selector COM0
# → {"ok":true,"capture_id":"...","log_path":"~/b-log/COM0_250117-143021.log",...}

serialwrap session log-stop --selector COM0
# → {"ok":true,"log_path":"...","line_count":42,"byte_count":1024,...}

serialwrap session log-status --selector COM0
# → {"ok":true,"active":true,"capture_id":"...",...}
```

特性：

- WAL（always-on）不受影響，agent log 是額外的 focused capture
- 每個 session 同一時間最多一個 active capture
- session detach 時自動停止 capture
- 預設路徑 `~/b-log`，可透過 YAML `defaults.log_dir`、profile `log_dir` 或 target `log_dir` 覆寫

### log_dir 組態

優先序：per-target `log_dir` > per-profile `log_dir` > YAML `defaults.log_dir` > `SERIALWRAP_LOG_DIR` env > `~/b-log`

```yaml
defaults:
  log_dir: "~/b-log"         # 全域預設
profiles:
  op3-template:
    log_dir: "/var/log/opi"   # per-profile 覆寫
targets:
  - com: COM1
    log_dir: "/tmp/com1-log"  # per-target 最高優先
```

### WAL 查詢

CLI 查詢：

```bash
serialwrap log tail-text --selector COM0 --limit 200                 # latest 模式（預設）：最新 200 筆
serialwrap log tail-raw  --selector COM0 --limit 200                 # 同上，含權威欄位
serialwrap log tail-raw  --selector COM0 --from-seq 100 --limit 200  # range 模式：自 seq > 100 增量讀取
serialwrap wal export --from-seq 0 --limit 500
```

`log tail-raw` / `log tail-text` 有兩種模式（#124）：

- **latest 模式（預設，省略 `--from-seq`）**：回傳符合條件的**最新 N 筆**（seq 升冪），對應「看目前板子輸出到哪」的最常見用法。
- **range 模式（顯式 `--from-seq N`，含 0）**：維持舊語意——自 `seq > N` 起回傳**最舊的 N 筆**，供增量讀取與老 client 相容。

兩者回應皆附 metadata 欄位：`from_seq`（實際使用值，latest 模式為 `null`）、`last_seq`（回傳紀錄的最大 seq，無紀錄為 `null`，可作下次 `--from-seq` 增量起點）、`current_seq`（WAL 目前 seq 計數）、`returned`（回傳筆數：`tail-raw` 計 WAL records、`tail-text` 計文字行數）、`truncated`（是否還有符合但被 `--limit` 截掉的紀錄：latest 模式指視窗**之前**還有更舊紀錄、range 模式指視窗**之後**還有更新紀錄）。

注意：查詢與 `truncated` 判定**僅涵蓋現行 `raw.wal.ndjson`**。WAL 輪替（rotation）後更舊紀錄保存在 `raw.wal.ndjson.<時戳>` 歸檔檔，不列入判定——rotation 剛發生時 latest 模式可能回不足 `--limit` 筆且 `truncated=false`；需要歸檔紀錄請直接讀取歸檔檔（`log tail-*` 與 `wal export` 皆僅讀現行檔）。

**WAL 檔案不存在時不再靜默回空（`WAL_MISSING`，#189）**：若 `current_seq > 0`（已寫過紀錄）而現行 WAL 檔不存在——代表稽核紀錄在 daemon 運行期間被移除，常見於外部工具刪掉整個 WAL 目錄——`log tail-raw` / `log tail-text` / `wal export` 一律回 `ok: false` ＋ `error_code: "WAL_MISSING"` ＋ 實際 `wal_path`，而不是 `ok: true` ＋ 空陣列 ＋ rc=0。所有回應（成功與否）都帶 `wal_path` 與 `wal_file_exists`，讓呼叫端分辨「查得到但沒有符合的紀錄」與「稽核檔案不見了」。全新 daemon 尚未寫過任何紀錄（`current_seq == 0`）時檔案不存在屬正常，不誤報。

daemon 在下一次 append 時會**自動重建**被刪掉的 WAL 目錄並輸出告警，但消失期間的紀錄無法復原。`wal export` 另回 `available_from_seq`（現行檔最小 seq）與 `rotated_out`（請求區間是否落在已輪替掉的範圍），使「這個區間本來就沒紀錄」與「曾經存在但已被 rotate 掉」不再都只是空陣列。

`serialwrap doctor` 的 **`wal_writable`** 檢查會實際驗證該目錄存在且可寫，**非 advisory**（稽核紀錄整個消失會拉低 doctor 整體 ok）；`wal_dir` 則以環境、config 與預設的共用優先序算出預期值，和 daemon 實際 `wal_path` 比對並維持 advisory WARN，兩者各司其職。

### WAL 管理

```bash
# 輪替現有 WAL 並重設 seq（daemon 不重啟，console 不斷線）
serialwrap wal reset

# 查詢目前 WAL seq（不需讀檔，無 race condition）
serialwrap wal current-seq
```

`wal.reset` 會將現有 `raw.wal.ndjson` 與 `raw.mirror.log` 改名為 `*.{timestamp}` 歸檔，然後重新從 seq 0 開始寫入。此操作**不影響任何已連線的 console PTY**。

### session.bind 冪等行為

當 session 已綁定同一 `device_by_id` 且狀態為 `READY` 或 `ATTACHED` 時，重複呼叫 `session.bind` 不會 detach 現有 bridge 或銷毀 console PTY。回傳值包含 `"already_bound": true`。

這使得外部 orchestrator（如 testpilot）可以安全地呼叫 `session bind` 而不必擔心打斷 human console。

說明：

- `log tail-text` 偏向人類閱讀（`lines` 為純文字行，另附 `from_seq`／`last_seq`／`current_seq`／`returned`／`truncated` metadata，#124）。
- `log tail-raw` / `wal export` 仍保留完整權威欄位。
- `log tail-raw` / `log tail-text` 預設為 latest 模式（最新 N 筆）；顯式 `--from-seq N`（含 0）走 range 增量語意（見上方「WAL 查詢」）。
- 可用 config.yaml 的頂層 `wal_dir` 固定 WAL / mirror log 目錄（例如另一顆磁碟或 `~/wal-archive`；**勿**與 agent capture 用的 `~/b-log` 混用，兩者用途不同見上方說明）；daemon 啟動環境中的 `SERIALWRAP_WAL_DIR` 仍保有最高優先序。兩者都不會改動 daemon socket / lock 的 `RUN_DIR`；`serialwrap doctor` 的 `wal_dir` 檢查會印出實際生效路徑並在不一致時 WARN。
- `stream tail` 為 legacy alias；新設計優先使用 `cmd result-tail`。

## 跨平台序列埠與 Windows human console（#84 PORT-1/PORT-2）

序列埠 I/O 已抽象為可替換的 `SerialPort` port（`sw_core/serial_port.py`），human console 亦支援 PTY / TCP 兩種 transport，使核心收發不再寫死 POSIX `termios`/PTY：

- **序列埠（PORT-1）**
  - **Linux/WSL（預設）**：`_PosixSerialPort`（termios 後端），與既往**逐位元組等價**；`select()` 多工序列埠 fd 與 console PTY 不變。
  - **Windows**：`_PySerialPort`（pyserial 後端）。`import sw_core.uart_io` 不再因 `termios`/`fcntl` 而 `ImportError`；`UARTBridge` 序列埠 RX/TX 對 `COMx` 運作。
  - 後端自動依平台選擇，`SERIALWRAP_SERIAL_BACKEND`（`auto`／`posix`／`pyserial`）可覆寫；`pyserial` 為 Windows 後端執行期依賴（`pyproject` `sys_platform=='win32'`）。
- **human console（PORT-2）**
  - **Linux/WSL**：PTY（minicom 開 `/dev/pts/N`），行為不變。
  - **Windows**：無 PTY → `UARTBridge` 開 `127.0.0.1` TCP listener，且 listener 講 **Telnet**（#131：accept 即主動協商 WILL ECHO／WILL SGA／DO SGA／WILL BINARY，入向吞協商並把 NVT 的 CR NUL／CR LF 摺疊為單一 CR、出向逸出 0xFF）——**TeraTerm（TCP/IP, Service=Telnet）或 PuTTY（Telnet）**連入即得逐字元互動與遠端回顯（體驗同 ssh），沿用 raw ownership / suspend-resume coexistence / RX fan-out（agent 下命令期間連線不中斷）。raw（Service=Other／PuTTY Raw）仍可連作備援，惟連線瞬間會見到 12 bytes 協商 greeting、且 0xFF 依 telnet 語意處理。連線端點見 `session list` 每個 session 的 `console_endpoint` 欄位（#131），或 `session console-attach` 回傳的 `endpoint`（`protocol: "telnet"`）。**Rust 0.5.1（BC-23）**在 session 層鏡像 TCP raw owner 的 lease，令 `self-test` 回報 `human_attached`／`human_active`，並套用閒置 soft preempt、agent interactive 仲裁與 reprobe 暫緩；明確 `interactive_close` 關閉仍登記 TCP client 的 human lease（不論是 mirror 或普通 lease），同步不會立即補回 mirror。self-heal、retained／stash 還原或 `interactive_open` 等既有授權路徑重新授予該 client 時，以目前 console lifetime 清除撤權，並維持各路徑修前的 Lease／LeaseIndex 記法；`interactive_open` 的普通 human lease 仍是 `Insert`，不帶 mirror 標記。detach、EOF、stale prune 與 release close-all 在 lifetime 離開 console table 時立即清除撤權，不必等待 EOF；已有 human lease 時，預設 line mode 的 bare `--source human` `command.submit` 終態為 `SESSION_INTERACTIVE_BUSY` 且零 UART TX。flash、handoff、release 等 guard 關閉期間不建立、不回放、不提升 TCP mirror lease，既有 mirror 簿記由同步路徑撤除，raw ownership、admission、suspend／resume、deferred input、回放與 raw／line 輸入路由維持修前 Rust 基線；guard 開放至下一次同步之間 TCP human 可能暫時沒有 mirror lease，agent command 依既有仲裁執行。PTY 與 Python 語意不變。`file.push`／`file.pull` 仍按 agent 路徑及既有傳輸 gate 執行。此包僅驗證 Linux native TCP listener 搭配 fake UART，Windows 原生與 Tera Term smoke 另行安排。
- 真機驗證：Windows 對 CH340（`COM8`，TxRx 短接 loopback）實測序列埠 start/RX/TX/WAL/clean-stop 與 TCP console raw/雙向/agent coexistence/斷線偵測全數通過。
- **Rust daemon 的 console 後端（Slice 2.2）**：依平台選擇——Linux/WSL 為 PTY、Windows 為 loopback Telnet listener；`SERIALWRAP_CONSOLE_BACKEND`（`auto`／`pty`／`tcp`，不分大小寫）可覆寫，Linux 上設 `tcp` 即走與 Windows 相同的 Telnet listener（每個 bridge 一個 `127.0.0.1` ephemeral port，recover／clear 後重新綁定），`session console-attach` 回 `{"client_id": null, "endpoint": "127.0.0.1:<port>", "transport": "tcp", "protocol": "telnet"}` 且不開 lease（OD-85），`session list` 每列都有 `console_endpoint`。listener 只綁 `127.0.0.1`：**同機任何本機使用者都能連線**（OD-12 信任範圍），請部署在單人工作站。選配 com0com Serial console 於 `config.yaml` 的 `windows.serial_console`（`{<DUT COM>: {console_port, peer_port}}`）設定；對應 DUT bridge 與 TCP listener 建立後，daemon 開啟 `console_port`，外接終端連接 `peer_port`。兩端埠自動排除於裝置列舉，格式錯誤時整個鍵忽略並寫一筆 WARNING。

### Windows Daemon（PORT-4）

Windows daemon 以 **TCP loopback** 取代 AF_UNIX 做 RPC 控制通道，使 serialwrap CLI/agent 在 Windows 擁有完整指令路徑：

- **RPC endpoint**：預設 `tcp://127.0.0.1:48700`，可以 `--socket` 參數或環境變數 `SERIALWRAP_ENDPOINT`（覆寫整個 endpoint，如 `tcp://127.0.0.1:50000`）、`SERIALWRAP_TCP_PORT`（僅覆寫 port 部分）覆寫。daemon 啟動後會把有效 endpoint 寫入 `config.yaml::socket_path`，CLI `_resolve_endpoint` 自動讀取（#173 起 POSIX daemon 亦同，見下方「自訂安裝路徑與 config.yaml 同步」）。
- **Singleton 鎖**：`LockFileEx`（獨佔且不等待）+ TCP connect 探測（`WindowsSingletonLock`，`sw_core/lock_win.py`）。語意與 POSIX `SingletonLock`（flock + Unix socket probe）對齊：endpoint 可連 → `DAEMON_ALREADY_RUNNING`；stale → 取得檔案鎖。
- **COM 列舉與藍牙排除**：從 Windows registry `HKLM\HARDWARE\DEVICEMAP\SERIALCOMM` 列舉所有 COM port（`WindowsDeviceSource`，`sw_core/device_source.py`）；雙重排除藍牙——BTHENUM PortName 掃描（主判據）+ `bthmodem` device path 啟發式（兜底），確保藍牙裝置**永不被接管**。額外手動排除清單：`config.yaml::windows.exclude_coms`（如 `["COM3"]`）。
- **閒置非藍牙 COM 自動接管**：偵測到不在排除清單的 COM 時，daemon 以 `passthrough` profile 自動建立 session（可觀察 UART 輸出；靜默 30 秒後可升 `READY` 並下命令，但仍建議先 pin 有 prompt 的 profile 並 attach）。已持續被外部程序佔用的 COM **不會每輪自動輪詢重試**（與 POSIX dynamic-session 同語意；需拔插或手動 `session bind`/`session clear` 觸發）。
- **平台 seam 分檔**：三個後端由 `sw_core/platform_backends.py` 的 `select_rpc_backend()` / `select_lock_backend()` / `select_device_backend()` 依 `os.name` 自動選擇，環境變數 `SERIALWRAP_{RPC,LOCK,DEVICE}_BACKEND`（`auto`/`posix`/`win`）可覆寫：
  - RPC：`sw_core/rpc_posix.py`（Unix socket）↔ `sw_core/rpc_win.py`（TCP loopback `TcpRpcServer`）
  - Lock：`sw_core/lock_posix.py`（`SingletonLock` flock）↔ `sw_core/lock_win.py`（`WindowsSingletonLock` msvcrt）
  - Device：`PosixDeviceSource`（`/dev/serial/by-id`）↔ `WindowsDeviceSource`（SERIALCOMM registry）
- POSIX 路徑全程 byte-identical（shim 維持相容）。

### Windows 發佈 zip（`serialwrap-<版本>-windows-x86_64.zip`）

GitHub Release 除 Linux tarball 外，另附 `serialwrap-<版本>-windows-x86_64.zip`（由 GitHub hosted `windows-latest` 建置，`SHA256SUMS` 兩者皆列）。0.5.0 起 zip 內的 CLI 與 daemon 都是 Rust（`serialwrapd.exe`；0.4.1 附的是 Python daemon）。zip 仍附帶私有的 CPython 3.12.3 runtime（`py\`，含 PyYAML、pyserial 與 `sw_core`），不需系統 Python。**未做程式碼簽署**（SmartScreen 可能警告，請以 SHA-256 核對），**不含 com0com**。安裝（PowerShell）：

```powershell
# 1. 以 SHA256SUMS 核對下載檔
(Get-FileHash .\serialwrap-<版本>-windows-x86_64.zip -Algorithm SHA256).Hash.ToLower()
# 2. 解到暫存位置，再從 versions\<版本>\bin 執行 setup
Expand-Archive .\serialwrap-<版本>-windows-x86_64.zip -DestinationPath $env:TEMP\swinst
& $env:TEMP\swinst\serialwrap-<版本>-windows-x86_64\versions\<版本>\bin\serialwrap.exe setup --on-demand
# 3. 安裝根為 %LOCALAPPDATA%\Programs\serialwrap；把其 bin\ 加入 PATH
serialwrap.exe --version; serialwrap.exe doctor
```

`setup` 必須由 `versions\<版本>\bin\serialwrap.exe` 執行（只有這份與 `release-manifest.json` 同層）；zip 頂層 `bin\` 的副本只是穩定入口。要用工作排程器監管改下 `setup --windows-task`。PyInstaller 的 `serialwrap.exe`／`serialwrapd.exe` 仍照發供既有使用者。要對既有 tag 補傳 zip，手動觸發 release workflow 的 `workflow_dispatch`（輸入 tag）。

Windows 的 `setup` 與升級會在啟動 daemon 前探測本機 RPC 埠。管理動作的 endpoint 優先序是明確 `--endpoint`／`--socket`、`SERIALWRAP_ENDPOINT`／`SERIALWRAP_TCP_PORT`、`config.yaml` 的 `socket_path`，最後才是內建預設；TCP endpoint 只接受 loopback。只有內建埠 `48700` 無法 bind 時，setup 才由低到高檢查 `48701` 至 `49151`，並把選到的 endpoint 寫回 `socket_path`，讓排程工作與 daemon 使用同一埠。環境變數或 config 明確指定的埠失敗時不會自動更換，setup 會回報檢查提示。可用 `netsh int ipv4 show excludedportrange protocol=tcp` 查詢 Windows 保留區間。daemon 執行期 bind 失敗也會提示檢查保留埠及修改 `socket_path`／`SERIALWRAP_TCP_PORT`，但不會自行換埠。setup 的 health ping 逾時時會檢查 singleton lock；鎖仍持有就不啟動第二個 daemon，鎖可取得並釋放才會判定 daemon 未執行。update、rollback 與監管模式切換都保留已選定的 `socket_path`。config 回復會保留內容、mode 與 owner/group，但不保留 POSIX ACL 與延伸屬性；若有設定，回復後請重新套用。

### Windows 選用元件：com0com

Windows 發佈組合可附 com0com 3.0.0.0 虛擬序列埠 driver（已發佈的 release zip 不含，OD-78），預設不安裝；一般 serialwrap 安裝與更新仍不需要管理員權限。明確執行 `serialwrap setup --with-com0com` 才會由 bundle 內 helper 單獨請求 UAC，並安裝預設 COM20／COM21 pair。執行 `serialwrap setup --remove-com0com` 可移除此 pair。拒絕 UAC 或 helper 失敗不會讓基本安裝失敗，結果會列在 `optional_components.com0com`。Spike 1 剩餘項目在 HVCI 開啟的機台全數通過前仍標示為實驗性。套件附 GPLv2 授權、com0com 3.0.0.0 原始碼連結與書面提供承諾。

#### 建置 Windows 可執行檔（PyInstaller）

`serialwrapd.exe` / `serialwrap.exe` 以 PyInstaller one-file 打包（`serialwrap.spec`）。

正式 release（push `v*` tag）會由 `release.yml` 的 `publish-windows-exe` job 在 `windows-latest` 自動建置並把兩個 exe 附到該 tag 的 GitHub Release assets（與 wheel 並列），一般使用直接下載即可。需在本機自行建置時：

```powershell
# 建置（自動安裝 PyInstaller，-Clean 旗標清除 build/ dist/ 後重建）
.\scripts\build_windows.ps1 -Clean

# 煙霧測試（--help 即驗收）
dist\serialwrapd.exe --help
dist\serialwrap.exe --help
```

- `serialwrap.spec` 已設定 `hiddenimports = ["winreg", "msvcrt", "serial", "yaml"]` 與內嵌 `sw_core/assets/`。
- `dist/` 與 `build/` 已在 `.gitignore`，不入版控；實機整合驗收於 Task 14 進行。

#### 啟動 Windows Daemon

```powershell
# 建議路徑（#131）：daemon start 於 Windows 直接可用——
# 預設 bind tcp://127.0.0.1:48700、detached 啟動（關閉終端機不殺 daemon）、冪等
serialwrap.exe daemon start

# 進階：手動前景執行（除錯用）
serialwrapd.exe --socket tcp://127.0.0.1:48700
python -m sw_core.daemon

# CLI 操作免 --endpoint（#131：預設自動連 tcp loopback；config.yaml 殘留
# unix socket_path 時自動 fallback 到 tcp canonical 並印 stderr 提示）
serialwrap.exe daemon status
serialwrap.exe session list
serialwrap.exe cmd submit --selector COM0 --cmd "ver"

# Windows 感知診斷與操作指南（#131）
serialwrap.exe doctor
serialwrap.exe skill --platform windows
```

- `daemon start` 的 daemon 定位順序（DF-05，P1 T18；POSIX 與 Windows 相同）：發佈組合 `release-manifest.json` 的 `components.daemon.launcher.path`（manifest 由 `SERIALWRAP_RELEASE_MANIFEST` 指定，未指定時取 bundle 根的 `release-manifest.json`）→ release exe（PyInstaller 凍結）同層 `serialwrapd.exe`／PATH 上的 `serialwrapd` → 與 `serialwrap` 同目錄的 `serialwrapd`（Windows 為 `serialwrapd.exe`）→ 原始碼 checkout 的 `serialwrapd.py` → `python -m sw_core.daemon`（pip/pipx 安裝）。偵測到 release manifest 時，`serialwrap doctor` 另附非 advisory 的 `version_pairing` 檢查（SC-25）：CLI 與 daemon 版本須等於 bundle 版本，並比對 launcher／runtime／套件樹與 SKILL 資產雜湊；純 Python 安裝的 doctor 輸出不變。
- `--endpoint` 在 Windows 的 `daemon start` 開放 **loopback tcp://** 作為本機 bind 位址（非 loopback 照舊 `REMOTE_NOT_SUPPORTED`；POSIX 行為不變）。

> ⚠️ Windows 尚無 systemd 監管（PORT-8）。長期使用建議以 Windows Task Scheduler 或 NSSM 管理 `serialwrapd.exe` 生命週期；`device release` / `device attach` 編排已可用（底層 COM release/reclaim primitive 可用）。

> ⚠️ **安全提醒（Windows TCP RPC）**：Windows daemon 的 RPC 控制通道走 `127.0.0.1` TCP，**本機任意行程與使用者均可連線並下任何 RPC 指令**（不同於 POSIX AF_UNIX 依賴檔案權限與 `dialout` 群組保護）。單人開發機可接受；多人共用 Windows 機請注意此風險，token 驗證機制為後續 follow-up。

> **COM namespace 說明**：serialwrap 給 session 的內部 selector 標籤（COM0／COM1…）與 Windows 實體埠名（COM3／COM8…）是兩個獨立 namespace；`session list` 會同時顯示（如 `device_by_id=COM8`、session `com=COM0`），屬正常行為。

### Windows MCU flash（設計決策）

Linux 的 `/dev/ttyMCU`（PTY-bridge + sync-probe + baud 鏡射，#55）在 Windows **不適用也不需要**：Windows 的韌體升級工具直接獨佔開啟該 UART `COMx` 自行燒錄。serialwrap 在 Windows flash 流程唯一要做的是 **detach（release）該 COM port**——關閉自身 handle 讓外部工具獨佔開啟、燒完再 reclaim，對應 **#54 device release/handoff** 語意（**非** #55）。底層 stop/close / start/re-open primitive 已可用；完整的 `device release`/`device attach` 使用者編排透過 Windows daemon（PORT-4，已完成）即可操作。

> ⚠️ 範圍：本 Windows 支援涵蓋 **PORT-1（序列埠）**、**PORT-2（TCP human console）** 與 **PORT-4（Windows daemon：TCP RPC、msvcrt singleton、SERIALCOMM 列舉）**。其餘 OS 邊界——`/proc` peer 偵測（PORT-5）、`/dev` 裝置列舉（PORT-6）、WAL 目錄 fsync（PORT-7）、systemd/dialout 監管（PORT-8）——仍為 Linux-only。

## 測試

```bash
python3 -m pytest -q tests/
```

亦可用 unittest；但 unittest 不載入 `tests/conftest.py` 的 env 隔離與 live guard 防線，**有 production daemon 的機器一律以 pytest 為準**（#120，詳見 `CLAUDE.md` 測試政策）：

```bash
python3 -m unittest discover -s tests -v
```

常用單測：

```bash
python3 -m pytest tests/test_session_bind.py -v
python3 -m unittest tests.test_multiagent_e2e -v
python3 -m unittest tests.test_session_bind -v
```

### Rust CLI 建置、Bundle 與生命週期管理（Stage 1B）

Stage 1B 將 20 個 CLI 群組全數以 Rust 原生實作（`DELEGATED_GROUPS` 委派集合為空），並交付原生 daemon 生命週期、監管模式切換與原子更新／回滾：

- **原生群組（20 個）**：`device`、`session`（含 `console-attach`／`console-detach`）、`alias`、`cmd`、`stream`、`log`、`file`、`wal`、`mcu`、`event`、`profile`、`skill`、`remote`、`daemon`、`connect`、`benches`、`supervision-mode`、`service`、`setup`、`doctor`。全部 20 個群組均為原生執行，無委派殘留。

#### 建置與 Bundle

```bash
# 建置 Rust workspace
cargo build --workspace

# 建立開發 bundle（輸出至 target/mkbundle-dev）
./scripts/rust/mkbundle.sh --dev
```

#### 首次安裝

```powershell
# 1. 預設使用 Windows Task 排程監管安裝（使用者身分，無須管理員特權）
serialwrap setup --windows-task

# 2. 選用安裝 com0com 虛擬序列埠驅動（需要系統管理員提權，SC-36，OD-15）
serialwrap setup --with-com0com
```

#### 生命週期與監管管理

- **生命週期控制**：`daemon restart` 提供具備 two-reader 安全防護之重啟機制（有序停止舊 daemon、等待行程於 10 秒內完全結束並釋放裝置控制代碼，確認釋放後再啟動新實例）。
- **監管模式切換**：`supervision-mode set <MODE>` 可在 `on-demand`、`systemd-user`、`systemd-system`、`windows-task` 與 `windows-service` 之間動態切換（Windows 上 `windows-service` 輸出 `pending_sudo` 指令由管理員執行）。切換前執行嚴格之安全預檢與原子交接（`daemon.handoff_stop`）：若有 Flash 燒錄、檔案傳輸、活躍操作或探測不明時一律拒絕切換，且此保護**不受 `--force` 影響**（`--force` 不覆寫交接護欄，只在輸出標記 `force_ignored:true`）。
- **Windows Task 監管**：`windows-task` 透過 Windows Task Scheduler（`schtasks`）排程工作進行監管，設定 `ExecutionTimeLimit=PT0S`，常駐背景運行並於使用者登入時自動啟動，崩潰時自動重啟（`RestartOnFailure`）。`daemon stop` 停止期間會暫時停用排程工作、停完再恢復；若 stop 中途被打斷（Ctrl-C、關閉視窗），工作會停在停用，因此 `daemon start`／`service start` 只在監管切換 hold（`autostart-hold.json`）與更新／回滾 journal（`install-journal.json`）都不存在時，才先恢復啟用再 `schtasks /Run`。任一 hold 存在時略過 `/ENABLE`，維持原本 `/Run` 回應與 exit code，並在 stderr 說明 hold（#276）。start 會等安裝鎖最多 5 秒、autostart 鎖最多 15 秒。鎖逾時維持 exit code 2 與 `TIMEOUT`（或鎖錯誤傳出的碼），並帶原有 `message`：安裝鎖為 `phase=install_lock`，autostart 鎖為 `phase=update_autostart_hold`、`reason=autostart_lock_timeout`；不以 `hint` 取代，也不執行 `/Run`。取得兩把鎖後會重讀 `config.yaml`；若監管模式已不是 `windows-task`，會釋放生命週期鎖並依新模式重新分派原命令一次；`daemon start` 重讀為 `on-demand` 時會繼續走 daemon 啟動流程。hold 檢查及 `/ENABLE`／`/Run` 都在生命週期交易共用的既有 `.install.lock` 與 `autostart.lock` 內完成。涉及 `windows-task` 的 `supervision-mode set` 也會取得安裝交易鎖，逾時可能回 `TIMEOUT` 與 `phase=install_lock`。`setup` 復原涉及 `windows-task` 的切換 hold 前，也會先取得既有安裝交易鎖，即使 hold 已存在而 `.install.lock` 尚未建立。
- **版本回滾**：`setup --rollback` 透過 `install-journal.json` 原子回滾至上一有效版本之二進位檔、Python runtime 與監管排程設定。第一次從 pipx 的 0.3.2 換成 bundle 時沒有上一個 bundle 版本，因此 `setup --rollback` 不能回到該 pipx 安裝：命令回 `INVALID_ARGS`（`rollback_unavailable`），且不改動現場。手動回到 0.3.2 不是受支援的降級。
- **0.3.x daemon 執行中直接升級（OD-48、SC-39）**：0.3.x daemon 不支援 `daemon.handoff_stop`。`setup` 正向辨識它（版本低於 0.4.0、為 bundle `versions/` 以外的 pipx Python daemon 行程）後，flash 或忙碌時拒絕；否則把舊行程資訊記進 `install-journal.legacy.json`，以原監管手段停止（為 unit 的 MainPID 時 `systemctl stop`，否則 RPC `daemon.stop`；不硬殺）。舊行程樹結束、且沒有同使用者行程持有 UART，連續 5 秒（上限 330 秒）才切換，之後啟動新 daemon。整個無法檢查的同使用者行程（`/proc/<pid>/fd` 讀不到，或 fd 條目全部被拒；有 systemd user session 的機器上即 `(sd-pam)` 與 `systemd --user`），只要送出 stop 時就已存在（以 pid 與啟動時間比對），不論四個 uid（real、effective、saved、fs）是否都是自己（常駐的 setuid `fusermount3` 也放行），在其餘同使用者行程都未持有 UART 時不擋切換，改列在 `legacy_stop.uninspectable_procs`（pid、start_ticks、comm、reason，以及 `uid_match`〔`all`；`partial`，例如 setuid 工具；`unknown`〕與 `uids`）並標註 `holders_status: "partial"`。stop 後才出現的無法檢查行程（例如 non-dumpable 的 `ssh-agent` 或 setuid UART 工具）不論 uid、停止前快照取得失敗（此時任何無法檢查的行程都不放行）與其他掃描失敗仍會等到上限；掃描中行程結束或等待中拔除裝置不算失敗。已知代價：停止前就已在執行的 setuid 工具若在等待期間才打開 UART，不會被擋。逾時回應附最後一次輪詢的 `holders_status`、`uninspectable_procs`、`before_stop_snapshot`、`daemon_scan`，以及 `last_unstable`（穩定窗最後一次被打斷的時間與原因）。0.4.0 本身在這類機器上會等滿 330 秒，升級到 0.4.0 時請先停止 0.3.x daemon。後續步驟失敗時還原安裝，但**不會**重啟舊 daemon；回應附 `legacy_daemon_stopped`、`restored` 與 `restart_hint`。升級時請明確指定目前的監管模式（`--user`、`--system --with-sudo`、`--on-demand`）；不加旗標時與 0.3.2 相同會自動選擇。

#### 首次安裝與更新錯誤處置對照表

| 階段 (`phase`) | 常見錯誤碼 (`error_code`) | 操作者處置指南 |
|---|---|---|
| `update_safety_check` | `SESSION_BUSY`, `FLASHING_BUSY` | Target 正處於 flash 燒錄、檔案傳輸或命令執行中；等待完成後重試（`--force` 不會覆寫） |
| `update_confirm_released` | `TIMEOUT`, `DEVICE_STILL_HELD` | 舊 daemon 未能在 10 秒內完全終止或裝置未釋放；確認行程退出後重試（未進行切換） |
| `install_lock` | `TIMEOUT` | 回應帶 `phase=install_lock` 與鎖錯誤訊息；確認是否有並行之 `setup` 實例正在執行 |
| `update_verify` / `rollback_verify` | `CHECKSUM_VERIFY_FAILED` | 安裝包 SHA256 或 release-manifest 校驗失敗；重新取得或重新打包安裝 bundle |
| `update_start_and_verify` | `DAEMON_EXITED`, `DAEMON_NOT_READY` | 新版 daemon 啟動或健康檢查失敗；系統已自動回退至原始版本 |
| `update_autostart_hold` | `INTERNAL_ERROR`, `NEEDS_SUDO`, `TIMEOUT` | 抑制排程工作自動重啟失敗；鎖逾時回應帶 `reason=autostart_lock_timeout` 與訊息；檢查使用者權限或並行操作 |
| `revert_pending` / `install_recover` | `SESSION_BUSY`, `TIMEOUT` | 復原時停止目前 daemon 被拒；等待 daemon 閒置後再次執行 `setup` 完成復原 |

#### 部署與驗證參考文件

- [Agent 權限模型與部署規範](docs/rust-refactor/deploy/agent-permission-model.md)
- [Windows 安裝、更新與回滾作業指南](docs/rust-refactor/deploy/windows-install-update-rollback.md)
- [Agent 權限驗證工具](scripts/rust/verify_agent_perms.py)

#### A/B 黑箱驗證

```bash
# Linux A/B 差分黑箱驗證（對照 Python 基線）
./scripts/rust/ab_blackbox.sh --profile debug

# Windows 原生黑箱驗證（透過 PowerShell / WSL interop）
./scripts/rust/win-blackbox.sh
```

### 隔離實例測試裝置 allowlist（OD-11／SC-19）

僅供隔離的測試實例使用（拋棄式 daemon、com0com 等虛擬 COM pair）。allowlist 讓 daemon 只發現與選取明確列出的裝置名稱；它不關閉 per-UART 獨占鎖（BC-04）、不更換 serial backend，也絕不繞過 Tier 2 獨占與交接規則。

- 設定方式：環境變數 `SERIALWRAP_TEST_DEVICE_ALLOWLIST=COM7,COM8`（逗號分隔，逐字比對 `DeviceInfo.by_id`），或 `config.yaml` 的 `windows.test_device_allowlist: [COM7, COM8]`。兩者並存時環境變數優先。
- 只有 `SERIALWRAP_STATE_DIR`、`SERIALWRAP_RUN_DIR`、`SERIALWRAP_CONFIG_DIR` 三者都明確設定、且都不等於預設路徑時才生效。不符合即拒絕啟動：stderr 輸出 `serialwrapd: TEST_DEVICE_ALLOWLIST_REJECTED: <原因>`、exit 2，且在建立任何 state、run 或 lock 檔之前就結束。`windows.test_device_allowlist` 不是字串 list 時同樣拒絕啟動。若 `config.yaml` 存在但無法讀取或解析、且未以環境變數提供 allowlist，隔離實例同樣拒絕啟動（`invalid config.yaml: <例外類別名>`）；非隔離實例維持原行為。
- 生效時 `serialwrap daemon status` 會顯示 `test_device_allowlist: {"enabled": true, "coms": [...], "source": "env"|"config"}`；未生效時不輸出此鍵。

### 實機穩定性測試（#122）

重大更新**部署到本機系統後**（有 production daemon＋兩塊真板），跑手動觸發、無人在場的實機穩定性套件。它用已安裝的 `serialwrap` CLI 操作 live daemon 與真板（部署驗收）——**不 import `sw_core`、不被 `pytest` 收集、不進 CI、不入 wheel**。

```bash
python3 -m realhw --tier p0,p1                    # P0 煙霧（×8）＋P1 核心穩定性（×20）
python3 -m realhw --tier remote                   # remote 隧道實機族（×7，需 docker）
python3 -m realhw --tier longrun --duration 48h   # 長跑無人看護（省略 --duration 時預設 32h）
```

報告落 `~/b-log/realhw-reports/<ts>/`。逐 case 對照與 P2 手動程序見 [`docs/func-test/realhw-stability-checklist.md`](./docs/func-test/realhw-stability-checklist.md)。

### TestPilot 回歸測試（#155）

只有實機才現形的已修 bug，固化成 TestPilot plugin（`serialwrap_regression`，位於 `regression/`）：10 個 Scenario Family 對應已 CLOSED 的 issue，分鐘級、常跑（改動後／發版前）。與上方穩定性套件（soak／插拔破壞）不同，它只問一件事——**以前修好的，有沒有壞回去？** 每個 case 都 pin 部署版 CLI 路徑，preflight 在 client↔daemon 版本歪斜時整場拒跑（#154 防線）。

```bash
# 一次性：把 plugin 裝進 TestPilot venv（editable、dev-only）
~/.local/share/testpilot/.venv/bin/pip install -e regression/

testpilot list-plugins                                        # 應出現 serialwrap_regression
testpilot run serialwrap_regression                           # 非破壞性 family
testpilot run serialwrap_regression --case f3-fail-error-code # 單一 case
```

破壞性 family（F9 開機/U-Boot——會 reboot 板子；F10 帳密隔離——暫時 device 交接）受 gate 管控：在 `regression/serialwrap_regression/testbed.yaml` 設 `allow_destructive: true` 才會跑（否則記 SKIP）。報告落 `~/b-log/regression-reports/tp-<ts>/`。case↔issue 對照與「從新修好的 bug 新增 case」SOP 見 [`docs/regression-plugin.md`](./docs/regression-plugin.md)。

<a id="rust-refactor-benefits-zh"></a>

### Rust 重構：基線比較與效益（0.5.0）

本節只用 repo 內已入庫的資料呈現 Rust 重構前後的效益，沒有補新量測。數字後的括號是來源（相對 repo 根目錄的路徑與欄位）；標「計算」的是由同一來源的欄位換算，標「推論」的不是量測。數字分三類：

- **Python 0.4.1 對 Rust 0.5.0**：長跑的延遲、吞吐、錯誤、stuck 與 RSS（「長跑條件」到「資源：RSS」）。候選是 0.5.0-rc.1，判定檔的 `run.daemon_version` 記為 `0.5.0`。每平台各跑一輪（n=1），沒有重跑。
- **Python 開發樹對 Rust**：WAL 微基準、事件延遲、CLI 往返。WAL 微基準與事件延遲的 Python 端是 2026-10-29 的重構開發樹（VERSION 仍為 0.3.2，不是 v0.4.0、v0.4.1 的祖先），已含 BC-01。WAL 微基準所用的 `sw_core/wal.py` 與 v0.4.1 是同一個 blob，事件延遲所用的 Python daemon 則與 v0.4.1 不完全相同。CLI 往返比的是同版原始碼的 Python CLI 對 Rust CLI。Rust 端也不是 0.5.0 release。
- **只能定性**：基線的選擇、DF 回修、契約、測試與 L1 鎖、Windows 支援演進、成本。這些沒有同口徑的前後數字。

下文的簡稱：

| 簡稱 | 路徑 |
|---|---|
| Linux 基線判定檔 | `evidence/stage0/baseline/linux/release-gate.json` |
| Linux 候選判定檔 | `evidence/stage2/longrun/linux/release-gate.json` |
| Windows 基線判定檔 | `evidence/stage0/baseline/windows/release-gate.json` |
| Windows 官方判定檔 | `evidence/stage2/longrun/windows/release-gate.json` |
| OD-110 判定檔 | `evidence/stage2/longrun/windows/od110/release-gate-od110.json` |
| Linux 延遲檔 | `evidence/stage2/longrun/linux/latency/latency-linux.json`（方法見 `evidence/stage2/longrun/linux/latency/METHOD.md`） |
| Windows 延遲檔 | `evidence/stage2/longrun/windows/latency/latency-windows.json`（方法見 `evidence/stage2/longrun/windows/latency/METHOD.md`） |

#### 比較什麼、為什麼基線是 0.4.1

- 能嚴格比較的只有一組：同一套 `lr-mixed` 引擎、同樣的負載、同一台實機上，Python daemon 0.4.1 基線對 Rust daemon 0.5.0-rc.1 候選，Linux 與 Windows 各 24 h（`evidence/stage2/longrun/README.md`；四份判定檔的 `mode`、`run.daemon_version`）。
- 這組比到的只是「daemon 換語言」：
  - 0.4.1 已是 Rust CLI 加 Python daemon（`docs/rust-refactor/plans/00-master-plan.md` 的版號表）。基線判定檔的 `run.cli_identity` 與 `run.deployed_content.daemon_live` 也顯示，受測 CLI 是版本目錄的 `bin/serialwrap`，daemon 是版本目錄 `py/` 內的 Python 直譯器。
  - 0.4.1 也已含 Stage 0 的 Python 修正：19 個 DF 已回修到 Python 並發布（見「重構流程的效益」）。
  - Stage 1 CLI 改寫與 Stage 0 修正的效益都已含在基線裡，所以這組數字會**低估**重構的整體效益（推論）。
- 基線選 0.4.1 的依據：
  - OD-10 第 2 點：「Stage 0 只跑**修正後** Python 48h 基線（兩平台各一次），修正前以既有 32h 歷史資料參考、BC-01 效能以微基準與短測驗證」（`docs/rust-refactor/owner-decisions-2026-10-15.md` 的 OD-10）。時數後來依 OD-94 改為每平台 24 h（`realhw/acceptance/longrun_acceptance.yaml` 的 `workload.min_continuous_duration_s` 為 86400；`CHANGELOG.md` [0.5.0] 的 OD-94 項）。
  - OD-102：OD-102 的裁決條目本身不在 repo，以下依 repo 內文件的引述。`realhw/acceptance/README.md` 的長跑一節寫「依 OD-102／OD-103 錯開執行：Windows Python 0.4.1 基線（COM6）→ Linux Python 基線 → …」；`evidence/stage2/longrun/README.md` 的開頭一段把候選長跑寫成「OD-102 規定的」，並寫明兩平台都以「同平台的 Python 0.4.1 24 小時基線」比較。0.4.1 是已發布的維護版（`docs/rust-refactor/plans/00-master-plan.md` 的版號表）。
- 0.3.2 只用在 OD-91 的 MCU 燒錄模擬 A/B：以 tag `v0.3.2`、origin/main 與 Rust daemon 跑既有的 flash、MCU RPC、handoff 與忙碌守衛案例，逐節點比較，每個差異都要有來源歸因（`CHANGELOG.md` [0.5.0] 的 OD-91 項；`tests/contract_blackbox/mcu_flash_parity.py`）。A/B 的結果報告不在 repo。
- 以 0.3.2 為基線、量化 Stage 0 到 Stage 2 整體效益的長跑，排在 Stage 3 之後，目前沒有資料。
- 舊的 32h 長跑（[32h 長時間穩定度測試摘要](#longrun-32h-history)）只能當歷史參考：
  - 測的是 v0.0.1 時期的程式碼：摘要由 commit 945a905e 寫入，`git describe --tags` 為 `v0.0.1-2-g945a905e`。
  - controller 遇到 session 不健康就自動重啟 serialwrap（31 個 run segment、30 次 daemon restart）。現行長跑保留現場、不自動重啟：四份判定檔的 `checks[id=fault_retention_attested].detail.auto_restart_disabled` 都是 true，引擎遇重大事件只停負載（`realhw/cases/longrun.py` 的模組說明）。
  - `lr-mixed` 引擎在 2026-07-20 才加入（commit 4b4c9c0b，最早出現在 v0.2.4）。引擎、板數、自動重啟與計數定義都不同，規格把那輪結果定為歷史診斷證據（`docs/rust-refactor/serialwrap-rust-spec-final.md` §15.11.5），不能和本節的數字並列比較。

#### 長跑條件

- 負載 `lr-mixed`（`realhw/cases/longrun.py`）：4 個 agent worker 輪流對各板送命令；輪次是 10 的倍數時做 interactive open/close，其餘 3 的倍數輪次做 background echo，其他輪次做 line `submit_and_wait`；每輪之間 sleep `uniform(0.5, 2.0)` s。1 個 human thread 每 2～5 分鐘在 COM0 輸入一行。snapshot 每 300 s、observer 每 10 s（`realhw/acceptance/longrun_acceptance.yaml` 的 `workload`）。
- 兩版的引擎與負載契約相同：五份判定檔的 `run.engine_files_sha256`、`run.cases_yaml_sha256`、`acceptance.workload_contract_sha256` 都一樣。門檻檔的 revision 不同：基線以 `2026-11-20.1` 判定，候選以 OD-109 凍結的 `2026-11-21.1` 判定（判定檔的 `acceptance.revision`；`docs/rust-refactor/owner-decisions-addenda.md` 的 OD-109）。
- 凍結門檻（`realhw/acceptance/longrun_acceptance.yaml` 的 `thresholds`）：非預期錯誤率 ≤ 0.01 且不高於基線；每小時完成數 ≥ 基線的 0.95 倍；RSS 上限 Linux peak 40390／steady 40325 kB、Windows 48005／38585 kB，斜率 256 kB/h；比較容差為錯誤率 0.002、吞吐比 0.02、stuck 300 s。

| 平台 | 硬體 | 基線 0.4.1 | 候選 0.5.0-rc.1 |
|---|---|---|---|
| Linux | 兩塊 BRCM 板（COM0、COM1），human 只在 COM0 | 2026-11-20T10:27:05Z 起，86403 s | 2026-11-21T10:52:40Z 起，86402 s |
| Windows | Orange Pi 3 一塊板（實體 COM6，selector COM0），4 個 worker 共用 | 2026-11-20T00:10:53Z 起，86402 s | 2026-11-21T10:49:33Z 起；68125 s 時引擎以 `both_boards_stuck` 自行停止；OD-110 有效段到 2026-11-22T05:29:16Z（18.66 h） |

（判定檔的 `run.started_at_utc`、`run.duration_s` 與 `counts` 的鍵；`evidence/stage2/longrun/README.md`；`evidence/stage2/longrun/windows/od110/truncation-receipt.json` 的 `cutoff`）

- **Windows 候選的官方判定是 FAIL**。2026-11-22T05:29:17Z COM6 被 Windows 重新列舉，session 停在 DETACHED，`last_error` 為 `ATTACH_FAILED:FileNotFoundError`，之後的 agent 命令都回 `SESSION_NOT_READY`（`evidence/stage2/longrun/windows/od110/detached-session-list.json`）。擁有者依 OD-110 排除擾動區間、接受有效的 18.66 h、不重跑（`docs/rust-refactor/owner-decisions-addenda.md` 的 OD-110）。OD-110 重算判定檔本身的 `release_gate_result` 仍為 FAIL（18 PASS、2 FAIL、5 INSUFFICIENT_EVIDENCE；OD-110 判定檔的 `checks[].result`）；擁有者依 OD-110 豁免 `engine_verdict`、`continuous_duration`、`worker_liveness`、`observation_gaps`、`safety_double_holder`、`resources`、`error_rate_relative`（`docs/rust-refactor/owner-decisions-addenda.md` 的 OD-110；`evidence/stage2/longrun/README.md`）。所以目前**沒有完整 24 h 的 Windows Rust 證據**；下文的 Windows 一律比「基線 24 h 全程 → 候選有效段」。
- attach 失敗後不自動重試是 0.4.1 與 0.5.0 共有的限制（`contracts/session_last_errors.yaml` 中 `ATTACH_FAILED:*` 的 `auto_reprobe` 在 `attached`、`detached` 皆為 false；`evidence/stage2/longrun/README.md`），列為 0.5.0 已知問題 #300。0.4.1 在同一情境下沒有實測。
- `realhw/acceptance/README.md` 的 runbook 寫四輪都在 Orange Pi 3 上；Linux 的實際硬體以判定檔 `counts` 的 COM0／COM1 鍵與 `evidence/stage2/longrun/README.md` 為準，是兩塊 BRCM 板。
- 兩平台的數字不能互相比較：Windows 的 4 個 worker 共用一塊板的鎖，估計佔用率約 96%，line p50 約 3.2 s；Linux 約 1.7 s。記憶體的量測口徑也不同（見「資源：RSS」）。

#### 效能：延遲與吞吐

line 延遲有 harness 設下的下限：`submit_and_wait` 送出後固定等 1.5 s，之後每 0.5 s 輪詢一次 `cmd status`（`realhw/drivers.py` 的 `settle_s`、`poll_s`），所以最小值約 1.5 s、以 0.5 s 為階，量的是 harness 看到結果的時間，不是 daemon 的執行時間。background 結果每 1 s 輪詢一次（`realhw/cases/longrun.py` 的 `BG_POLL_INTERVAL_S`），`bg_result` 的解析度約 1 s。submit 事件在取得板鎖之前寫入，延遲也含等鎖時間。不受輪詢下限影響的只有 interactive 與 background submit→accepted。分位數用 nearest-rank，只計成功完成的命令，單位為秒，格式為「基線 → 候選」。

**Linux**（Linux 延遲檔的 `runs.<run>.latency['*|<mode>'].<指標>`）

| mode：指標 | n | p50 | p90 | p99 | p99.9 | max |
|---|---|---|---|---|---|---|
| line：`submit_to_done_s` | 76201 → 76441 | 1.711 → 1.699 | 3.212 → 3.194 | 4.401 → 4.340 | 8.201 → 5.073 | 14.058 → 13.018 |
| interactive：`submit_to_done_s` | 10303 → 10864 | 0.112 → 0.163 | 1.694 → 1.605 | 2.836 → 2.774 | 3.469 → 3.748 | 10.533 → 10.782 |
| background：`submit_to_accepted_s` | 38106 → 38225 | 0.009 → 0.004 | 1.434 → 1.440 | 2.627 → 2.601 | 3.638 → 3.277 | 11.397 → 9.204 |
| background：`bg_result_latency_s_field` | 38102 → 38220 | 0.557 → 0.511 | 0.956 → 0.912 | 1.050 → 1.002 | 1.073 → 1.018 | 11.100 → 10.463 |
| background：`submit_to_bg_result_s` | 38102 → 38220 | 0.857 → 0.805 | 2.069 → 2.027 | 3.277 → 3.185 | 4.580 → 4.050 | 12.023 → 10.466 |

- line 與 background 的中位數差在量測解析度內。line 的 p99.9 由 8.201 降到 5.073 s；超過 6 s 的 line 只出現在有 human 的 COM0，由 84 筆降到 22 筆（`runs.<run>.line_tail_gt_6s_attribution` 兩個鍵相加，計算）。
- interactive 的 p50 變慢，0.112 → 0.163 s（最小值 0.0038 → 0.0257 s）；原因從事件檔無法判定。

**Windows**（Windows 延遲檔的 `runs.<run>.segments.<區段>.latency['*|<mode>'].<指標>`；基線取 `full`，86400.789 s；候選取 `effective_od110`，從開始到截斷點 67182.824 s）

| mode：指標 | n | p50 | p90 | p99 | p99.9 | max |
|---|---|---|---|---|---|---|
| line：`submit_to_done_s` | 51575 → 39701 | 3.228 → 3.288 | 4.924 → 4.992 | 5.715 → 5.777 | 5.987 → 6.022 | 6.305 → 7.232 |
| interactive：`submit_to_done_s` | 4829 → 4773 | 2.076 → 1.897 | 3.681 → 3.534 | 4.256 → 4.298 | 4.558 → 4.442 | 4.691 → 4.828 |
| background：`submit_to_accepted_s` | 25790 → 19853 | 1.961 → 1.998 | 3.590 → 3.630 | 4.190 → 4.244 | 4.367 → 4.382 | 4.712 → 4.697 |
| background：`bg_result_latency_s_field` | 25794 → 19856 | 0.578 → 0.563 | 0.969 → 0.969 | 1.094 → 1.079 | 1.141 → 1.141 | 1.188 → 2.937 |
| background：`submit_to_bg_result_s` | 25790 → 19852 | 2.536 → 2.564 | 4.160 → 4.212 | 4.944 → 4.997 | 5.233 → 5.263 | 5.428 → 5.878 |

- 原始延遲大半是板鎖排隊：估計的板鎖佔用率 0.9605 → 0.963（`comparison_effective_vs_baseline.lock_busy_fraction_est`），估計等鎖時間的中位數 1.753 → 1.789 s（`segments.<區段>.lock_wait_est_s` 的 `*` 鍵）。上表的差異主要反映排隊，不是 daemon。
- 扣掉排隊後的服務時間（估計值，取平均；`comparison_effective_vs_baseline.service_time_est_s` 的 `mean_diff_ms`）候選比較慢，見下表。這是 CLI 子行程、RPC 與 daemon 的合計，兩版的 CLI 又是不同 build，不能只歸因給 daemon。

| Windows 動作（服務時間估計，平均） | 基線 → 候選（s） | 差 |
|---|---|---|
| line（扣掉 1.5 s settle） | 0.0792 → 0.0932 | +14.0 ms |
| interactive open＋close | 0.0782 → 0.0903 | +12.1 ms |
| background 提交 | 0.0395 → 0.0466 | +7.1 ms |

- WAL 拆解（`comparison_effective_vs_baseline.wal_decomposition_s`）：估計取得鎖到 WAL 記下 TX 的中位數 0.0456 → 0.0457 s，WAL TX 到 prompt 回來 0.0231 → 0.0235 s，human 輸入從 WAL TX 到輸出行 RX 0.0125 → 0.0131 s。
- line 的最大值 7.232 s 出現在候選一段原因不明的 RX 停頓前後（有效段 WAL 相鄰紀錄的最大間隔 4.261 s，`segments.effective_od110.wal.largest_gaps_wall_s`），原因從證據檔無法判定。
- 兩次長跑各有一次系統牆鐘往回跳（基線 −1.541 s、候選 −1.493 s，`runs.<run>.clock_steps_observer`）。跨過跳變的配對不計入延遲與服務時間（服務時間鏈排除基線 15 筆、候選有效段 14 筆，`segments.<區段>.service_chain_excluded`），完成數與錯誤數不受影響。

**吞吐**（閉迴路負載）

| 平台 | 每小時完成數 | 變化 | 各 worker 的比值（判定檔，門檻 ≥ 0.95） |
|---|---|---|---|
| Linux | 5191.7 → 5230.1 | +0.74% | 1.0022～1.0161，8 個鍵全 PASS |
| Windows | 3425.344 → 3447.667 | +0.652%（每小時提交數 −0.997%） | 0.9909～0.9960，4 個鍵全 PASS |

（Linux：Linux 延遲檔的 `runs.<run>.throughput['*'].completed_per_h`、Linux 候選判定檔的 `checks[id=throughput_relative]`。Windows：Windows 延遲檔的 `comparison_effective_vs_baseline.throughput['*']`，分母是區段的 wall 長度，候選為 18.6619 h；OD-110 判定檔的 `checks[id=throughput_relative]`，分母是引擎的 68125 s，含已排除的 DETACHED 區段，所以比值較低；Windows 官方判定檔扣掉非 READY 區間後為 1.0046～1.0098）

- 吞吐是閉迴路：每個 worker 等前一個動作結束才送下一個，line 另有 1.5 s settle，每輪之間再隨機睡 0.5～2.0 s。完成數只能說明「沒有變慢」，不是容量量測。兩平台的變化都在吞吐容差 0.02 內，結論是**不比基線差**。
- Windows 依 mode 拆開：line 與 background 每小時完成數是基線的 0.98998 與 0.98999 倍，只有 interactive 是 1.27141 倍（`comparison_effective_vs_baseline.throughput_by_mode`）。interactive 變多，是因為被 `SESSION_BUSY` 拒絕的比例從 22.589% 降到 0.317%（`comparison_effective_vs_baseline.interactive_session_busy_share`）。Linux 完成數的增加也對應到 interactive `SESSION_BUSY` 拒絕減少（699 → 136，見「穩定度」；推論）。所以 +0.652%、+0.74% 都不能解讀成整體變快。

#### 穩定度

| 項目 | Linux：基線 → 候選 | Windows：基線 → 候選有效段 |
|---|---|---|
| 非預期錯誤 | 19 → 10，全在 COM0 | 0 → 2 |
| 非預期錯誤率 | 1.5246e-04 → 7.966e-05 | 0 → 3.108e-05（OD-110 判定檔為 6.2e-05，見下） |
| 錯誤類型 | 基線：FLUSHED_BY_RECOVERY 15、回報 done 但 stdout 沒有 marker 4；候選：FLUSHED_BY_RECOVERY 9、回報 done 但 stdout 沒有 marker 1 | 候選 2 筆都是 line、回報 done 但 stdout 沒有 marker |
| 預期拒絕（不算錯誤） | 2398 → 1876：`busy` 1699 → 1740、interactive `SESSION_BUSY` 699 → 136 | 3768 → 1843：`busy` 1826 → 1822、interactive `SESSION_BUSY` 1942 → 21 |
| unresolved／bg_lost | 0／0 → 0／0 | 0／0 → 2／0（截斷點後才完成，見下） |
| stuck（連續非 READY） | 兩板都是 0 s → 0 s | 0 s → 0 s（官方判定檔的 COM0 有 929.99～943.72 s 的未結束區段） |
| daemon 重啟 | `liveness_restart` 0 → 0，pid 全程不變 | 同左 |
| WAL 安全掃描 | 302287 → 302992 筆，`loss_flags`、`unauthorized_tx`、`cross_context_replay`、`dangerous_auto_resend` 皆為空 | 360117 → 276660 筆（候選為全程），同樣皆為空 |
| 雙重持有 | `safety_double_holder` events 0 → 0 | events 0 → 0；排他性探測 288 → 224 筆全為 `exclusive`；候選此項判 INSUFFICIENT_EVIDENCE（`detail.reason` 為 `probe_gap`，COM0 67444.7～67825 s；依 `evidence/stage2/longrun/README.md`，缺口落在排除區間內），依 OD-110 豁免 |
| 判定 | 基線 17 PASS＋8 NOT_APPLICABLE_BASELINE → 候選 25／25 PASS | 基線 `baseline_result` PASS → 候選官方 **FAIL**；OD-110 重算的 `release_gate_result` 仍是 **FAIL**（18 PASS、2 FAIL、5 INSUFFICIENT_EVIDENCE），其中 7 個非 PASS 項依 OD-110 豁免 |

（判定檔的 `counts['*']`、`stuck`、`walscan`、`checks[].result`、`checks[id=liveness_restart]`、`checks[id=safety_double_holder]`、`baseline_result`、`release_gate_result`，Windows 候選欄取 OD-110 判定檔；錯誤類型與拒絕拆分取 Linux 延遲檔的 `runs.<run>.unexpected.items`、`runs.<run>.rejects.total`，以及 Windows 延遲檔的 `segments.<區段>.unexpected`、`segments.<區段>.rejects.total`、`segments.<區段>.exclusivity_probes`、`segments.<區段>.observer.daemon_pids`）

- Linux 是一次 24 h 對一次 24 h，錯誤率的差值遠小於 0.002 容差，結論是**不比基線差**，不能寫成「錯誤減半」。
- Windows 有 2 筆命令在截斷點前送出、截斷點後才完成（一筆 line `done`、一筆 background `bg_result:done`，`segments.effective_od110.cut_by_segment_end`）。判定器把它們算成 unresolved，所以 OD-110 判定檔的錯誤率是 (2＋2)÷(64340＋2＋2)＝6.2e-05；以「完成＋非預期」為分母，實際是 3.108e-05（`segments.effective_od110.unexpected.rate_vs_completed_plus_unexpected`）。這高於基線的 0，但在 0.002 容差內；判定器的 `error_rate_relative` 仍判 INSUFFICIENT_EVIDENCE（OD-110 判定檔的 `checks[id=error_rate_relative].detail['*'].result`），依 OD-110 豁免。
- Windows 那 2 筆經 WAL 逐筆核對為 #294 B 型，即 human 與 agent 同時操作同一 session，屬 0.5.0 已知問題（`evidence/stage2/longrun/README.md`）。Linux 候選那 1 筆，同一份 README 描述為「human 行被拆段時 agent 插入」。
- Windows 候選全程另有 2860 筆 `SESSION_NOT_READY`（line 1716、background 858、interactive 286），全部在 05:29:17Z 之後；全程錯誤率因此是 0.0426（Windows 官方判定檔的 `counts['*'].error_rate`；Windows 延遲檔的 `segments.full.unexpected.by_mode_detail`）。
- Linux 的 `safety_double_holder` 中，`holder_unknown_samples` 兩邊都是 8648，等於全部 observer 樣本；這項在 Linux 只靠 multi_open、foreign_holders 與其他 serialwrapd 的掃描判定（`realhw/acceptance/gate.py` 的 `_double_holder_check`）。

#### 資源：RSS

| kB | Linux（VmRSS）：基線 → 候選 | Windows（WorkingSetSize）：基線 → 候選有效段 |
|---|---|---|
| 首值 | 30372 → 14224 | 37064 → 11816 |
| 峰值 | 32312 → 22428 | 38404 → 35396 |
| 穩態（判定器定義） | 32260 → 22032 | 30868 → 33906 |
| 末值 | 32064 → 22128 | 30868 → 34020 |
| 斜率（kB/h） | −9.53 → +55.17 | −233.106 → +31.939 |
| 共同窗口 [4 h, 18.66 h) 的中位數／斜率 | — | 30802 → 33890／−22.036 → −32.695 |
| 有效快照（應有 288） | 287 → 287 | 287 → 224 |
| 判定 | 候選 PASS（上限 40390／40325／256） | 候選數值在上限 48005／38585／256 內，但快照數不足判 INSUFFICIENT_EVIDENCE，依 OD-110 豁免 |

（Linux 基線判定檔的 `checks[id=resources].detail.calibration`、Linux 候選判定檔的 `checks[id=resources].detail.stats`，Linux 延遲檔的 `runs.<run>.resources` 重算結果相同；Windows 延遲檔的 `segments.<區段>.resources` 與 `rss_common_window`，與 Windows 基線判定檔、OD-110 判定檔的 `checks[id=resources]` 相同）

- Linux 候選的峰值與穩態比基線低約 30%（−30.6%、−31.7%，計算），但斜率由負轉正；+55.17 kB/h 在 256 上限內，24 h 內看不出是否收斂。
- Windows 候選的穩態比基線**高** 9.8%（計算）。兩邊的窗口長度不同（24 h 對 18.66 h），改看共同窗口一樣較高（中位數 30802 → 33890 kB）。基線的首值高於穩態：t 為 2–3 h、3–4 h、4–5 h 的每小時中位數分別是 38404、36208、30932 kB（Windows 延遲檔 `segments.full.resources.hourly_median_kb` 的鍵 `2`、`3`、`4`），之後才穩定，所以它的負斜率不代表持續下降。
- Linux 量的是 daemon 行程的 VmRSS，Windows 量的是 WorkingSetSize（`realhw/procobs.py`），口徑不同，兩平台不能互相比較。CPU、thread、fd／handle 兩邊都沒有可比較的資料。

#### 長跑以外的量測（Python 開發樹對 Rust）

| 量測 | Python | Rust | 來源 |
|---|---|---|---|
| WAL append p50／p99（ms） | 1.010／3.207 | 0.0211～0.0216／0.0505～0.0591 | `docs/rust-refactor/reviews/p5-evidence/od61-wal-s1w-wsl2-86b54d8/README.md`；同目錄 JSON 的 `append_ns` |
| WAL rotate 最大停頓（ms） | 902.3 | 41.3～55.2 | 同上，`rotate_max_ns` |
| 事件延遲 release_request，idle（ms） | max 154.2～156.4 | p99 6.54～7.11（max 11.84～76.32） | `docs/rust-refactor/reviews/p5-evidence/event-latency-od45-python-diagnostic-r7-261029.json`、`docs/rust-refactor/reviews/p5-evidence/event-latency-od45-rust-r7-261029.json` 的 `runs` |
| 事件延遲 release_request，flood 20000 B/s（ms） | max 14.7～28.3 | p99 6.05～8.07（max 9.62～30.59） | 同上 |
| 事件延遲 stop_request、command_cancel（ms） | p99 皆 ≤ 3.42 | p99 皆 ≤ 1.88（max ≤ 16.08） | 同上 |
| CLI 往返 `daemon status` p50／p95（ms） | 約 155／220 | 約 16／20 | `docs/rust-refactor/release-0.4.0-plan.md` 的 CLI 效能段 |

- **WAL（OD-61）**：行程內 WalWriter 微基準（S1-W：4 流 × 10,000 筆 × 1,024 B，rotate 64 MiB，不節流），不含 daemon、序列埠與 RPC。WSL2 主機（AMD Ryzen 9 9900X，ext4），2026-10-29 同一時段，Python 一輪、Rust 三輪。
  - Python 端是 86b54d8 的開發樹（`git describe --tags` 為 `v0.3.2-584-g86b54d8d`，不是 v0.4.0、v0.4.1 的祖先）。JSON 的 `env.artifacts.cli` 寫 `serialwrap 0.3.2`，那只是 VERSION 字串：這棵樹已含 BC-01（commit b707ad6e），`sw_core/wal.py` 與 v0.4.1 是同一個 blob。v0.3.2 的 WAL 寫入沒有量過。
  - rotate 停頓取決於 fsync 當下的髒頁量；同主機前一次量測，Python 只有 108～132 ms，所以倍數不穩定。
  - 兩邊都高於規格 §1.2 的原生門檻；Rust 依 OD-66 的 WSL2 門檻判定三輪 PASS（`docs/rust-refactor/reviews/p5-fix-responses.md` 的 F200、F201）。
- **事件延遲（OD-45 r7）**：外部量測「RPC 送出 → 回應」，4 核 Linux 主機（`docs/rust-refactor/reviews/p5-t22-gate-run.md` 第 7 輪）。
  - 兩邊都從 1b83da9d 建置（兩份 JSON 的 `identity.source_commit`）。Python 端的 VERSION 寫 0.3.2，但已含 BC-01；`git describe --tags` 為 `v0.3.2-591-g1b83da9d`，不是 v0.4.0、v0.4.1 的祖先（`git merge-base --is-ancestor`），`sw_core`＋`serialwrapd.py` 與 v0.4.1 相差 16 個檔（`git diff --shortstat 1b83da9d v0.4.1 -- sw_core serialwrapd.py`），所以這個 Python daemon 不是 0.4.1 基線。Rust 是 P5 的 build，不是 0.5.0。
  - Python 是診斷模式，每輪 50 樣本（p99 等於 max）；Rust 每輪 500 樣本。兩邊不對稱。
  - 判定都是 INSUFFICIENT_EVIDENCE（上限值未凍結，`verdict`、`reasons`）。Python 的 r6 另判 FAIL：idle release_request 有一輪 max 255.37 ms，超過 250 ms 上限（`docs/rust-refactor/reviews/p5-evidence/event-latency-od45-python-diagnostic-r6-261029.json`）。
  - 差一個數量級以上的只有 idle 的 release_request：Python max（n=50，等於 p99）154.2～156.4 ms 對 Rust p99 6.54～7.11 ms，約 22～24 倍（計算）；改比 max 對 max 也有約 2.0～13.2 倍（計算）。flood 下 Python max 14.7～28.3 ms 對 Rust p99 6.05～8.07 ms 只差約 1.8～4.7 倍（計算），Rust 的 max 9.62～30.59 ms 與 Python 的 max 重疊，最高的 30.59 ms 還高於 Python 的 28.3 ms。stop_request 與 command_cancel 的 p99 兩邊都在幾 ms 內，但 Rust 的 max 最高 16.08 ms（command_cancel idle 第 1 輪），Python 的 max ≤ 3.42 ms（`runs[].max_ms`）。
- **CLI 往返（Stage 1）**：Rust CLI 對同版原始碼的 Python CLI，兩邊連同一個 Python daemon，在 WSL2 高背景負載下量測，不是標準環境，Windows 未量。這是 0.4.0 的效益，已含在 0.4.1 基線內，所以長跑比較看不到。

#### 重構流程的效益（只能定性）

- **DF（缺陷修正）回修**：`contracts/behavior_changes.yaml`（revision 11）共登記 27 個 DF。
  - 19 個也修到 Python，並隨 0.4.0、0.4.1 發布：DF-01～17、DF-19（0.4.0）與 DF-25（0.4.1）。依據是 v0.4.1 tag 的 `contracts/behavior_changes.yaml` 中這 19 個為 IMPLEMENTED（`changes[].status`、`applies_to.python.min_version`），以及 `CHANGELOG.md` 的 [0.4.0]、[0.4.1]。其中 8 個是 CLI 或 setup 項目（0.4.x 出貨的 CLI 已是 Rust），11 個屬 daemon 端。
  - 7 個只在 Rust 修，Python 保留原行為：DF-20～24、DF-26、DF-27（依各項的 `compatibility_impact`）。
  - DF-18 的 Python 修正（`os.rename` 改 `os.replace`）只在 v0.5.0 的程式樹，沒有隨任何 Python daemon 版本發布。
  - 這些 DF 多半是依定稿規格盤點 Python 時找到的（`docs/rust-refactor/plans/spec-reconciliation.md` §1.2「DF：缺陷與安全修正（兩邊都修）」），屬重構流程的效益，不全是 Rust 語言的效益（推論）。
  - 目前的 `status` 欄位是 21 IMPLEMENTED、6 APPROVED、0 VERIFIED（VERIFIED 只由擁有者標記），不能直接當完成度。
- **測試數**（靜態計數，不展開參數化；`git ls-tree -r --name-only <tag> -- tests crates`、`git grep -c -E '^\s*(async )?def test_' <tag> -- tests`、`git grep -c -E '#\[(tokio::)?test' <tag> -- crates`）見下表。新增的 pytest 有很大一部分是 gate、契約與 A/B 黑箱，不等於產品覆蓋同比例增加。

| 測試數 | v0.3.2 | v0.4.1 | v0.5.0 |
|---|---|---|---|
| `tests/` 的 `test_*.py` 檔／`def test_` | 147／1759 | 340／4602 | 425／5415 |
| `crates/` 的 `.rs` 檔／`#[test]`＋`#[tokio::test]` | 0／0 | 194／1116 | 449／3721 |

- **行為契約**：v0.3.2 沒有 `contracts/`；v0.4.1 有 564 個檔案，v0.5.0 有 601 個（`git ls-tree -r <tag> -- contracts/`）。v0.5.0 的 `contracts/error_codes.yaml` 定義 100 個錯誤碼，`contracts/rpc_schema.json` 的 `x-methods` 列出 55 個 RPC 方法；登記檔共 68 筆（BC 5、SC 36、DF 27）。
- **L1 必要節點鎖**（`tests/acceptance/l1_required.lock.json` 的 `sets`）：v0.3.2 沒有；v0.4.1 有 10 個集合、5306 個不重複 nodeid；v0.5.0 有 61 個集合、10849 個（pytest 7142、cargo 3707）。
- **Windows 支援演進**：
  - v0.3.2：Python daemon 已支援 Windows（pyserial 序列埠、TCP loopback RPC、Telnet console，#84、#131），release 附 PyInstaller 打包的 `serialwrap.exe`／`serialwrapd.exe`（v0.3.2 tag 的 `.github/workflows/release.yml` 中 `publish-windows-exe` job）。
  - 0.4.1：開始發布 Windows zip（OD-78），內容是 Rust CLI／launcher 加 Python daemon，runtime 為自帶的 CPython 3.12.3（`CHANGELOG.md` [0.4.1]）。
  - 0.5.0：zip 內的 daemon 改為 Rust。Windows 官方判定檔的 `run.deployed_content.daemon_live[0].image_path` 指向版本目錄的 `bin\serialwrapd.exe`，基線則是 `py\python.exe`。Rust daemon 提供 Windows TCP/Telnet console 與選配的 com0com console（`CHANGELOG.md` [0.5.0]）。L1 鎖中 Windows 平台在各集合的列數（含跨集合重複）由 v0.4.1 的 5442 增到 v0.5.0 的 13070，不重複 nodeid 由 4407 增到 6808（`sets.*.windows.nodeids`）。這也是第一次有 Windows 的 24 h 基線對候選長跑（官方 FAIL，依 OD-110 接受有效段）。

#### 成本與已知問題

- **安裝產物大小**：repo 內沒有可引用的量測，本節不列數字。
- **0.5.0 仍內附 Python runtime，也仍需要 `/usr/bin/python3.12`**：
  - Linux：v0.5.0 的 `scripts/rust/mkbundle.sh` 仍在 `assemble_bundle()` 內以 `python3 -m venv --copies` 建立 `py/`；Stage 2 只把 manifest 的 `components.daemon.implementation` 改成 `rust`、`entry` 改成 `bin/serialwrapd`。`install.sh` 仍檢查 `/usr/bin/python3.12`（`PYTHON312_DEFAULT` 與需求檢查），不符就 exit 2；v0.5.0 與 v0.4.1 的 `install.sh` 逐字相同。
  - Windows：zip 的 `versions\<版本>\py\` 仍含 CPython 3.12.3 embeddable、PyYAML／pyserial 與 `sw_core`（`scripts/rust/mkbundle-windows.ps1` 檔頭說明）。
  - Python daemon 退役排在 Stage 3（1.0.0，`docs/rust-refactor/plans/00-master-plan.md` 的版號表），0.5.0 還沒有拿到「去除 Python 相依」的效益。
- **程式規模**（`git grep -c '' <tag> -- ':(glob)sw_core/**/*.py' serialwrapd.py` 與 `git grep -c '' <tag> -- 'crates/**/*.rs'` 的各檔計數加總，含空行與註解；少了 `:(glob)` 會漏掉 `sw_core/` 第一層的檔案）見下表。0.5.0 同時帶著兩份實作：Python daemon 仍在程式樹與 bundle 內（v0.4.1 → v0.5.0 只改了 2 個檔，即 DF-18），Rust 端約 26.7 萬行（含測試）。

| 程式行數（檔數） | v0.3.2 | v0.4.1 | v0.5.0 |
|---|---|---|---|
| Python：`sw_core/**/*.py`＋`serialwrapd.py` | 19,522（53） | 29,480（62） | 29,480（62） |
| Rust：`crates/**/*.rs`（含測試） | 0（0） | 92,142（194） | 267,061（449） |

- **0.5.0 已知問題**（0.5.1 修復狀態已逐項標註；`docs/rust-refactor/stage2-release-install.md` 的「已知問題」）：
  1. 檔案推送中停止或重啟 daemon（#282、#296）。
  2. 停機時進行中的 `session self-test`、`session recover`、interactive 操作回 `EXCEPTION`（#297）。
  3. **0.5.1 已修（#294，含 #262／#271）**：0.5.0 可能讓 human prompt 或以 `=> ` 結尾的命令輸出提前完成 agent 命令，也可能從 regex match 起點裁掉沒有換行的 stdout。Rust 現在使用精確 echo／尾端邊界與可信來源互證；無 echo 且無 human 交錯時，即使 evidence 被清除或 READY 拒絕仍可由真正行首的 profile match 完成，並保留 NUL 與已知 prompt 前的同行輸出；Windows 長跑候選的 2 筆是 0.5.0 原行為。
  4. USB 序列埠短暫斷線又回來後不會自動接回（#300，0.4.x 也一樣）。Windows 長跑候選的官方 FAIL 由此而來。
  5. 升級安裝：Linux 有互動 console 連著時 `setup` 回 `SESSION_BUSY`；Windows 的 daemon 沒在執行時可能回 `TIMEOUT`，安全檢查也不讀 config.yaml 的 `socket_path`；bundle 目錄內留下的 `__pycache__` 會讓 checksum 驗證失敗。
  6. Windows zip 不含 com0com 選用元件。
- **不利或不確定的結果**（見上文各節）：
  - 長跑：Linux interactive p50 0.112 → 0.163 s；Linux RSS 斜率轉正（+55.17 kB/h）；Windows 非預期錯誤 0 → 2（在 0.002 容差內，但判定器的 `error_rate_relative` 判 INSUFFICIENT_EVIDENCE，依 OD-110 豁免）；Windows line 與 background 每小時完成數比基線少約 1%（0.98998、0.98999 倍；計算）；Windows line max 6.305 → 7.232 s、`bg_result_latency_s_field` max 1.188 → 2.937 s；Windows 每個動作的服務時間估計多 7.1～14.0 ms；Windows 穩態 RSS 高 9.8%；Windows 沒有完整 24 h 的 Rust 證據，OD-110 重算判定仍是 FAIL，只靠豁免接受。
  - 長跑以外：flood 下 Rust 事件延遲 release_request 的 max 最高 30.59 ms，高於 Python 的 28.3 ms；Rust stop_request／command_cancel 的 max 最高 16.08 ms，Python ≤ 3.42 ms。

#### 證據位置

| 內容 | 路徑 |
|---|---|
| 0.4.1 基線判定檔 | `evidence/stage0/baseline/linux/release-gate.json`、`evidence/stage0/baseline/windows/release-gate.json` |
| 0.5.0-rc.1 候選判定檔、OD-110 重算與說明 | `evidence/stage2/longrun/README.md`、`evidence/stage2/longrun/linux/release-gate.json`、`evidence/stage2/longrun/windows/release-gate.json`、`evidence/stage2/longrun/windows/od110/` |
| 延遲、吞吐、錯誤與 RSS 的重算（各含 METHOD.md、JSON、tools/、SHA256SUMS） | `evidence/stage2/longrun/linux/latency/`、`evidence/stage2/longrun/windows/latency/` |
| 長跑引擎、門檻與判定器 | `realhw/cases/longrun.py`、`realhw/drivers.py`、`realhw/procobs.py`、`realhw/acceptance/longrun_acceptance.yaml`、`realhw/acceptance/gate.py`、`realhw/acceptance/README.md` |
| 擁有者裁決、規格與版本規劃 | `docs/rust-refactor/owner-decisions-2026-10-15.md`（OD-10）、`docs/rust-refactor/owner-decisions-addenda.md`（OD-109、OD-110）、`docs/rust-refactor/serialwrap-rust-spec-final.md`（§15.11.5）、`docs/rust-refactor/plans/00-master-plan.md` |
| WAL 微基準、事件延遲、CLI 往返 | `docs/rust-refactor/reviews/p5-evidence/od61-wal-s1w-wsl2-86b54d8/`、`docs/rust-refactor/reviews/p5-evidence/` 的 event-latency-od45 系列、`docs/rust-refactor/reviews/p5-t22-gate-run.md`、`docs/rust-refactor/reviews/p5-fix-responses.md`、`docs/rust-refactor/release-0.4.0-plan.md` |
| 契約、行為變更登記、L1 鎖 | `contracts/`、`contracts/behavior_changes.yaml`、`tests/acceptance/l1_required.lock.json` |
| MCU 燒錄模擬 A/B（OD-91） | `tests/contract_blackbox/mcu_flash_parity.py` |
| 0.5.0 已知問題與安裝說明 | `docs/rust-refactor/stage2-release-install.md` |
| 32h 歷史資料 | [32h 長時間穩定度測試摘要](#longrun-32h-history) |

<a id="longrun-32h-history"></a>

### 32h 長時間穩定度測試摘要

> **歷史資料，不是現行基線**：這輪測的是 v0.0.1 時期的程式碼（摘要於 2026-03-23 由 commit 945a905e 寫入，`git describe --tags` 為 `v0.0.1-2-g945a905e`），controller 允許自動重啟 serialwrap，引擎、板數與計數定義都和現行的 `lr-mixed` 長跑不同，只能當歷史參考，不能和 0.4.1／0.5.0 的長跑數字並列比較。現行的基線比較見 [Rust 重構：基線比較與效益（0.5.0）](#rust-refactor-benefits-zh)。

對 `COM1` 做了一輪 **32 小時** 長時間穩定度測試，負載模型是：

- 4 個 agent source 持續送 `serialwrap cmd submit`
- 1 個 human console 透過 `tmux + minicom + tmux send-keys`
- controller 會持續監控 daemon / session 狀態；若 session 長時間不健康，會自動重啟 serialwrap，並把每段 run 納入統計

關鍵結果如下：

| 指標 | 結果 |
|---|---|
| 總時長 | `32:00:01` |
| 最長單次執行 | `01:15:17` |
| run segments | `31` |
| daemon restart | `30` |
| health failure | `30` |
| bridge rebuild | `0` |
| vtty change | `0` |
| human launch / stale / send | `29 / 1 / 5696` |

Agent 總量：

- submitted：`49,899`
- accepted：`48,396`
- done：`48,288`
- error：`27`
- status_timeout：`81`
- submit_fail：`1,503`

這輪長跑最重要的發現是：**主要不穩定模式不是 bridge rebuild 或 vtty 換號，而是 session 週期性卡在 `ATTACHED`、沒有回到 `READY`。**

run end reason 分布如下：

- `session_not_ready:ATTACHED`：`27`
- `session_not_ready:DETACHED`：`2`
- `daemon_health_fail`：`1`
- `completed`：`1`

也就是說，這次長跑真正暴露的主問題是 `ATTACHED -> READY` gating / recover 流程，而不是單純的 stale PTY。相關追蹤 issue：[#12](https://github.com/hamanpaul/serialwrap/issues/12)。stale PTY / primary PTY 變更問題仍另列於 [#11](https://github.com/hamanpaul/serialwrap/issues/11)。

### 下一步根因分析計畫

針對 issue #12，接下來建議優先做這幾件事：

1. 在 `ATTACHING -> ATTACHED -> READY` 路徑補更細的 event / log，包含 `login_fsm` probe、`ready_probe` nonce 與關鍵 session snapshot。
2. 把這次 32h controller 的負載縮成可在 1~2 小時內重現的 stress case，優先重現「卡在 `ATTACHED`」而不是只觀察 daemon restart。
3. 補 attach / recover gating 的 regression test，避免 session 無限停在 `ATTACHED`。
4. 修完後重新跑 long-run，驗收標準至少要把 `session_not_ready:ATTACHED` 造成的 restart 降到 `0`，且不能讓 human / multi-agent 協作退化。

## 真機驗證手法

### Bootloader（U-Boot）command profile 真機驗證

驗證 `uboot-template` 之類 bootloader command profile 能在真機進 `READY` 並下 line 命令時，
核心原則是**把驗證關進沙箱、完全不動 production daemon 設定**，失敗可隨時丟棄、零殘留。

**為何不直接在 production 上改**：profile 綁定是 detection-based，而 `uboot-template` 是
`passthrough`（auto-detect 不會自動選它，只能明確綁定）；且沒有乾淨的 runtime 改 profile 的
CLI（`bind` 只改 device、`recover`/`clear` 沿用舊 profile）。在 production 改要重設定 + 重啟，
會殺掉其他 COM、動到持久化狀態。

**隔離驗證步驟（dogfood `device release`/`device attach`）**：

1. **釋放 raw device**：`serialwrap device release --selector COMx --source agent:verify`
   —— production daemon 關閉該 UART FD、進 `RELEASED`，但**繼續運作、其他 COM 不受影響**。
2. **起受限的 throwaway daemon**：用獨立 socket/lock；關鍵是把
   `SERIALWRAP_BY_ID_DIR` 指到一個**只含目標裝置一條 by-id symlink** 的暫存目錄，避免它掃到
   其他裝置與 production 形成 two-reader 衝突。該 daemon 的 profile 加一段 `targets:` 把目標
   by-id **明確綁到 `uboot-template`**（繞過 auto-detect）。
3. **把板子弄進 U-Boot**：開 interactive lease → 送 `reboot` → 接著以 ~0.3s 間隔持續送鍵
   （space）約 30 秒，攔截「Hit any key to stop autoboot」視窗；若是 boot menu，送對應鍵
   （例如 `0` = Exit）掉到 U-Boot console（prompt 例如 `U-Boot> `）。（#130 的 boot quiet
   window 只 gate `source=system` 的自動 probe，**不擋 interactive lease 鍵擊**，此手法不受影響。）
4. **走完整 serialwrap 路徑驗證**：passthrough 不 probe，`session list` 觀察到 `state` 由 `ATTACHED` 在靜默 30 秒後自動升為 `READY`（期間不應有任何 TX）；`session self-test` 期望 `classification: PASSTHROUGH`、`recommended_action: none`（無 `probe_ok`，READY 的 passthrough 不 probe）→ `cmd submit --cmd 'printenv' --mode line`（期望框出 env dump；完成條件由 `uboot-template` 的 `prompt_regex` 提供，板子若不回 prompt 則加 `--completion-regex`）。
5. **還原**：送 `boot` 回正常 OS → 停 throwaway daemon → `device attach --selector COMx` 收回
   → 等板子開機穩定後（早期 PCIe/kernel 噪音會干擾偵測）重啟 production daemon，讓 detection
   重新綁回原 profile。

> 真機才抓得到的陷阱：(1) 多個 `passthrough` template 會搶 auto-detect 的通用 fallback，通用
> fallback 必須限定為非 command-capable 的 passthrough；(2) 實機 U-Boot prompt 可能是大寫
> `U-Boot> `，`prompt_regex` 要用 `(?mi)` 大小寫不敏感。

### Co-work 競爭/對抗測試（human + 多 agent 共用同一 COM）

驗證 human console 與多個 agent 同時存取同一 COM 時，single-writer 仲裁、輸出框定、
`human_active` 時間窗、soft preempt 與孤兒 liveness 等行為（對應 #51/#53）。在一顆有 shell 的
真機板（command-capable session，例如 op3-template）上跑：

**建置與步驟**

1. **tmux 開 minicom 模擬 human**：`tmux new-session -d -s cowork`，於 pane 內執行
   `serialwrap-minicom COMx`（broker minicom：自動 `console-attach` 並在 broker vtty 上開
   minicom）。`session console-list` 應出現第二個 console、`self-test` 回 `human_attached=true`。
2. **多 agent 並行存取**：開 2 個 subagent（或 2 條並行 CLI loop），各以不同 `--source` 連續
   `cmd submit --mode line`（送帶唯一 marker 的 `echo`），驗證每筆 `cmd status` 的 stdout 只含
   自己的 marker（無 cross-talk / 錯接）。
3. **tmux send-keys 模擬 human 操作**：`tmux send-keys -t cowork -l -- "echo HUMAN_MARK"` +
   `Enter`。真人鍵入後 `self-test` 應回 `human_active=true`；此時 agent `interactive-open` 應回
   `SESSION_INTERACTIVE_BUSY`（active human 不被搶）；human 命令在 minicom 畫面上各自獨立成行、
   不與 agent 輸出位元組交錯（deferral 生效）。
4. **kill minicom 再重接（退出再進入）**：以 PID `kill -9` 突然殺掉 minicom（不走 clean
   `console-detach`）→ `self-test` 應由 liveness 偵測 peer 消失、自動 detach 該 console、
   `human_attached=false`、`console_count` 回 1；重新 `serialwrap-minicom COMx` 即重新 attach、
   `human_attached=true`、可再次輸入。
5. **（選用）長時間壓力測試**：延長步驟 2~3 的並行回合數與時間，觀察 TX/RX 框定與 fairness。

> 額外驗證 soft preempt：human 閒置超過 `HUMAN_ACTIVE_WINDOW_S`（60s）後 `human_active=false`，
> 此時 agent `interactive-open` 會回 `soft_preempted=true`，且 human console **只降級不中斷**
> （`console-list` 仍在、owner 轉為 agent），agent close lease 後 human owner 還原。
>
> 注意事項：(1) **不要用 `pkill -f "minicom -D ..."`**——pattern 會 self-match 你自己的 shell
> cmdline；改用 `pgrep -x minicom` 取 PID 再 `kill`。(2) minicom 在 broker pts 上常顯示
> `Offline`（DCD 未拉起），不影響輸入轉送。(3) `log tail-raw` 預設為 latest 模式（最新 N 筆，#124），
> 直接 `serialwrap log tail-raw --selector COMx --limit 50` 即可驗證最新輸出；要從特定 seq 增量讀取才帶 `--from-seq`。

## Remote Support（serialwrap remote 隧道）

當 FAE 在海外（美國／歐洲電信客戶端）用 serialwrap 連接 DUT，台灣 RD 可用 `serialwrap remote` 讓 agent 對遠端 daemon 下命令：純 CLI 便利層，外包系統 `ssh` 建立 `-R`（reverse／expose，預設）或 `-L`（forward／connect，relay／雙 NAT 情境）隧道，background 常駐；**daemon 端零改動**，也不需要另跑 `socat`——`ssh -R` 可直接把遠端 TCP port 轉發到本機的 AF_UNIX socket（OpenSSH ≥ 6.7）。

### 責任邊界：可達性不是 serialwrap 的職責

`serialwrap remote` **不實作 NAT traversal**，它只在一個**本來就可達**的 SSH target 上建立、驗證與管理 forward 的 lifecycle。可達性從哪來——公網位址、公司 LAN、SSH jump host，或既有的 overlay／private network（Cloudflare Zero Trust private network、Tailscale、WireGuard、ZeroTier、site-to-site VPN）——都在 serialwrap 的關注範圍之外；它只需要一個系統 `ssh` 連得到的 `ssh_target`。

```
serialwrap RPC          session / command / file / log
      │
serialwrap remote       -R / -L / lifecycle / readiness / registry
      │
reachability provider   LAN / Cloudflare / Tailscale / WireGuard / VPN / jump host
      │
physical network        NAT / CGNAT / 公司 LAN / firewall
```

provider 專屬的細節屬於 `ssh_config`（host alias、`ProxyJump`）或 `--ssh-opt`，**不進 serialwrap 的 CLI**。刻意不提供 `--cloudflare`／`--tailscale` 之類的旗標，也不引入任何 provider SDK 或執行期依賴：auth、routing、DNS、device policy 本來就該由 provider 負責，而更換 connectivity provider 時 serialwrap 不應需要改 code。

### 拓樸一（preferred）：agent host 可達——`-R` 直接落在它身上

```
[FAE 現場，跑 serialwrapd]                          [台灣 RD / agent host]
serialwrap remote tester@AGENT_HOST:7777  --ssh -R-->  tcp://127.0.0.1:7777
（-R：本機 daemon socket 反向推到對端）                serialwrap --endpoint tcp://127.0.0.1:7777
```

overlay／private network 是合法的可達性來源；只要有 overlay，**即使兩端都在 NAT 後**這仍是常態拓樸——不需要 relay，也不需要成對的 `-L`：

```bash
# UART host
serialwrap remote --autossh agent:7777

# agent
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

`--autossh` 負責 ssh transport 的連線續命；overlay 自身的 reconnect 由 provider 處理，不是 serialwrap 的事。

### 拓樸二：UART host 可達——agent 用 `-L` 直接拉（無 `-R`、無 relay）

拓樸一的鏡像，也是「開發機想連一台在 NAT 後的 bench」通常該用的形狀：由 reachability provider 讓 **agent 主動 ssh 進 UART host**，agent 把對方的 daemon socket 拉回自己的 loopback。**UART host 端完全不需要跑 `serialwrap remote`。**

```bash
# agent 端（開發機）——UART host 端什麼都不用做
serialwrap remote -L --remote-socket /run/serialwrap/serialwrapd.sock tester@dut:7777
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

`--remote-socket` 的路徑取自 UART host 上 `serialwrap daemon status` 回報的值（`<run-dir>/serialwrapd.sock`）。那是該 daemon 自己的 socket，因此 ssh 登入的帳號必須在擁有它的群組內（0660）——否則 forward 建得起來但 `health.ping` 不通，readiness 會停在 `starting`。

搭配把 SSH 架在 overlay 上的 provider，這個形狀讓**兩端都只有出站連線**（遠端桌面工具用的就是這個模型），而且不必自己營運 relay。已由 `agent_pull` docker 拓樸端到端驗證（`tools/docker/remote_tunnel_test.sh`，realhw case `rm-topo-agent-pull`）。

### 拓樸三（fallback）：無可達性 provider 的雙 NAT——public relay

兩端完全互不可達時，才各自對一台雙方都連得到的 relay 撥出：UART host 用 `-R` 推上去，agent 用 `-L` 拉回來（見下）。

```
UART host  -- ssh -R -->  public relay  <-- ssh -L --  agent
```

這是「無 overlay、無路由」情境的 fallback，**不是**跨雙 NAT 的唯一解法。兩種拓樸下 `-R` listener 的信任邊界一致（loopback bind，或以 `--remote-socket` 改用遠端 unix socket）。

### UART host 端：起隧道（一行）

```bash
# -R 為預設：把本機 daemon 反向推到 tester@AGENT_OR_RELAY 的 127.0.0.1:7777
serialwrap remote tester@AGENT_OR_RELAY:7777
```

`serialwrap remote`（`sw_core/remote_tunnel.py`）行為：

- **background 常駐**：`ssh`／`--autossh` 以獨立 process group 背景執行，指令立即回傳。
- **跨行程檔案鎖 registry**：狀態落在 `<run-dir>/remote/`（`<port>.json` + `cm-<port>` ssh control socket）；POSIX 使用 `flock`，Windows 使用 `LockFileEx`，避免並發 tunnel 操作互相競爭。
- **readiness 確認**：回傳 `status`：`active`＝已驗證就緒可用；`starting`＝逾時（預設 10s，`--ready-timeout` 可調）但行程仍存活、尚未確認，需再 `serialwrap remote` 查或重試。
- **冪等 / 衝突偵測**：同 port 重複執行且 identity（role/target/port/local/remote_socket/via/ssh-opt 等雜湊）相同 → `already_running` no-op；identity 不同 → 拒絕並回 `TUNNEL_CONFLICT`（避免竊佔他人隧道或造成埠位混用）。

### Agent 端連線

- **direct**（agent host 就是上面 ssh 的對端）：
  ```bash
  serialwrap --endpoint tcp://127.0.0.1:7777 session list
  serialwrap --endpoint tcp://127.0.0.1:7777 cmd submit --selector COM0 --cmd "uname -a"
  ```
- **relay / 雙 NAT**（agent 與 UART host 互不可達，各自對 relay 撥出）：agent 端先
  ```bash
  serialwrap remote -L tester@RELAY:7777   # connect：把 relay 上的 7777 拉回本機 loopback
  ```
  回傳的 `endpoint`（預設 `tcp://127.0.0.1:7777`，或 `--local` 指定的 port）即為 agent 該用的 `--endpoint`。

支援的 `--endpoint` 格式：

| 格式 | 用途 |
|---|---|
| `<run-dir>/serialwrapd.sock` | 本機 Unix socket（預設；RUN_DIR 預設 `$XDG_RUNTIME_DIR/serialwrap`，可 `SERIALWRAP_SOCKET` 覆寫） |
| `unix://<run-dir>/serialwrapd.sock` | 本機 Unix socket（顯式 `unix://` 前綴） |
| `tcp://127.0.0.1:7777` | 透過隧道連接遠端 daemon（`serialwrap remote` 或手動 ssh 皆可） |

### 實例：以 Cloudflare 當 reachability provider（雙 NAT、不自養 relay）

要解的情境：agent（Claude Code／TestPilot／腳本）跑在**你的**機器上，透過**本機**的 `serialwrap` CLI 操作遠端 bench；兩台都在 NAT 後；你不想在本機裝 overlay client、也不想對 bench 建立系統級的 ssh 關係——只有 `serialwrap remote` 派生的那條 ssh 過去；而且不想自己養一台 relay VPS。

這就是拓樸二（agent-pull）配上 Cloudflare Tunnel 讓 bench 的 `sshd` 以 hostname 可達。**bench 跑的是 `cloudflared`，不是 `serialwrap remote`**。本機的 `cloudflared` 只是 serialwrap 那條 ssh 的 per-connection `ProxyCommand` helper——沒有 TUN、沒有路由、沒有常駐——所以它放在 `--ssh-opt` 而不是 `~/.ssh/config`。兩端都只有出站連線，雙 NAT 無所謂。

bench 端有兩條路線，本機的指令兩條路線相同。

**路線 A — Quick Tunnel。** 不需要 Cloudflare 帳號、不需要網域。hostname 每次重啟會換（像 tmate 的 token）、無 SLA——開發 bench 夠用。

```bash
# bench——放著跑（例如放 tmux 裡）。會印出類似
#   https://england-diesel-bras-belle.trycloudflare.com
# 只取 hostname 那段、去掉「https://」——ssh 的目標是 hostname，不是 URL。
#
# 這台 bench 若已經在跑 Named Tunnel，--config 指向一個「空檔」就不是可選的：
# cloudflared 的預設搜尋路徑含 /etc/cloudflared/config.yml，裸的 `tunnel --url`
# 會靜默沿用該檔的 `tunnel:`／`credentials-file:`，於是起的不是 Quick Tunnel，
# 而是**你那條 Named Tunnel 的第二個 connector**。它照樣印出一個 trycloudflare
# hostname，但那個 hostname 會拒絕 proxy handshake（`access ssh` 與 `access tcp`
# 都回 "websocket: bad handshake"）；同時 edge 還會把你的 production hostname
# 分流到這個多出來的 replica。
# 檢查啟動時那行 `Settings: map[...]`，裡面**不可以**出現 cred-file。
: > /tmp/qt-empty.yml
cloudflared --config /tmp/qt-empty.yml tunnel --url ssh://localhost:22
```

路線 A 已於 2026-09-21 以 cloudflared 2026.9.1 對同一台 bench 端到端實跑：純 ssh 經
Quick Tunnel 往返約 2.4 秒，`serialwrap remote -L` 一次就到 `status: active`（約 2.8
秒），`cmd submit` 拿到真實 UART 輸出。對 `*.trycloudflare.com` 用 `cloudflared access
ssh` **不需要帳號、也不需要 Access**。上面那個沿用設定的陷阱，就是實跑與原步驟唯一不符
的地方。

**路線 B — Named Tunnel，不開 Access。** 需要帳號裡掛著一個網域；換來固定 hostname。

```bash
# bench，一次性
# 瀏覽器：登入後必須「選 zone，再按 Authorize」，~/.cloudflared/cert.pem 才會落地；
# 在那之前 cloudflared 只會一直印 "Waiting for login..."（只登入帳號不夠）
cloudflared tunnel login
cloudflared tunnel create serialwrap-bench                 # 印出 <UUID>
cloudflared tunnel route dns serialwrap-bench dut.example.com
cat > ~/.cloudflared/config.yml <<EOF
tunnel: <UUID>
credentials-file: /home/<你>/.cloudflared/<UUID>.json
ingress:
  - hostname: dut.example.com
    service: ssh://localhost:22
  - service: http_status:404
EOF

# bench，常駐——放 tmux…
cloudflared tunnel run serialwrap-bench
# …或裝成開機服務。sudo 之下 `~` 是 /root，直接 `service install` 會報
# "Cannot determine default configuration path"：把 config 與該 tunnel 的憑證
# 搬到 /etc/cloudflared，並用 --config 明確指定。
sudo mkdir -p /etc/cloudflared
sudo install -m 600 ~/.cloudflared/<UUID>.json /etc/cloudflared/<UUID>.json
sed 's#^credentials-file:.*#credentials-file: /etc/cloudflared/<UUID>.json#' \
  ~/.cloudflared/config.yml | sudo tee /etc/cloudflared/config.yml >/dev/null
sudo cloudflared --config /etc/cloudflared/config.yml service install
sudo journalctl -u cloudflared -n 5 -o cat        # 期望看到 "Registered tunnel connection"
```

路線 B 已於 2026-09-16 以 cloudflared 2026.9.1 在 WSL2 Ubuntu 24.04 bench 端到端實跑：
純 ssh 經 Tunnel 往返約 3 秒，`serialwrap remote -L` 之上的 `cmd submit` 拿到真實 UART
輸出。上面兩處註解就是實跑與原步驟唯二不符的地方。

**本機**——兩條路線完全一樣，換 hostname 即可。
（`cloudflared access ssh` 只是 cloudflared 那個「把 ssh 經 Tunnel 代理出去」的子命令名稱；用它**不等於**啟用 Cloudflare Access——那是身份政策產品，這裡兩條路線都沒有開。）

```bash
serialwrap remote -L --autossh \
  --remote-socket /run/serialwrap/serialwrapd.sock \
  --ssh-opt=-o --ssh-opt='ProxyCommand=cloudflared access ssh --hostname %h' \
  tester@dut.example.com:7777

serialwrap --endpoint tcp://127.0.0.1:7777 session list
serialwrap --endpoint tcp://127.0.0.1:7777 cmd submit --selector COM0 --cmd "uname -a" --source agent:me
```

| | Quick Tunnel | Named Tunnel（不開 Access） |
|---|---|---|
| 需要 | 什麼都不用——連帳號都不用 | 帳號裡掛著一個網域 |
| bench 一次性設定 | 無 | `login` → `create` → `route dns` → `config.yml` |
| hostname | 每次重啟換 | 固定（所以 `--autossh` 才有意義） |
| 認證 | 純 ssh 金鑰 | 純 ssh 金鑰 |
| `BatchMode`／token 過期 | 不適用 | 不適用——不開 Access 就沒有 token |

bench 上的一次性前提，兩條路線相同：`sshd` 有跑且 `PasswordAuthentication no`（hostname 對外可達——金鑰是唯一的門）、本機公鑰在 `tester` 的 `authorized_keys`、`tester` 在擁有 daemon socket 的群組內（預設 systemd-system 安裝是 `dialout`；socket 為 `0660`）。`--remote-socket` 的路徑取自 bench 的 `~/.config/serialwrap/config.yaml`（`socket_path`）；systemd-system 預設是 `/run/serialwrap/serialwrapd.sock`。

接 serialwrap 之前先用純 ssh 驗里程碑——印得出 bench 的 hostname，上面那行 `serialwrap remote` 就一定通；印不出來，問題在 cloudflared／sshd 那層，跟 serialwrap 無關：

```bash
ssh -o 'ProxyCommand=cloudflared access ssh --hostname %h' tester@dut.example.com hostname
```

刻意不寫的：在 hostname 前面加 Cloudflare Access。Access 是「把服務發佈給組織、用身份政策管」的工具，對「我連我自己的 bench」是錯的量級；而且它的瀏覽器登入 token 會過期——撞上 serialwrap 強制的 `BatchMode=yes` 會靜默失敗。日後真要加，請用 service token（`cloudflared access ssh --service-token-id … --service-token-secret …`）。

定位用的對照：自養 relay（拓樸三）功能等價，差別只在誰養會合點。tmate 是同一種「別人養 relay、隨機 token 會合」的模型，但它橋的是 terminal 而不是 socket，所以它服務的是 agent 跑在 bench 上的情境，不是這一個。

### bench 代號：用 `connect <code>` 取代那條長指令

上面那些都能用，但每天真正要敲的那一行長到得存在筆記裡，而且把 bench 的身分（帳號、hostname、socket、金鑰、ProxyCommand）全寫死在指令裡。代號層把那份身分搬進設定檔，讓日常指令縮成一個詞——就是 AnyDesk 的形狀：**一台 bench 一個永遠不變的代號**。

```bash
serialwrap connect eit-test                       # 為該代號開隧道
serialwrap --bench eit-test session list          # 用代號定址，不必帶 --endpoint
serialwrap --bench eit-test cmd submit --selector COM0 --cmd "uname -a" --source agent:me
serialwrap benches                                # 有哪些代號、目前通不通
serialwrap connect eit-test --close               # 拆掉
```

`connect` 只是薄包裝：解析代號、展開成前面那條一模一樣的 `remote -L` argv，再重用同一條 spawn 路徑。傳輸方式與安全模型完全沒變——仍然是帶你自己金鑰的 ssh。

**`benches.yaml`** 放在 `~/.config/serialwrap/benches.yaml`（可用 `SERIALWRAP_BENCHES_FILE` 覆寫；`SERIALWRAP_CONFIG_DIR` 與 `XDG_CONFIG_HOME` 都會被尊重）。每個 bench 的五個欄位**全部必填**——沒有選填欄位，所以寫一半的條目會直接報錯，而不是靜默套用預設值：

```yaml
benches:
  eit-test:                                        # 代號——你自己取，這就是別名
    target: eit@eit-test.example.com               # user@host；帳號由你維護
    remote_socket: /tmp/serialwrap/serialwrapd.sock  # bench 自己的 daemon socket
    local_port: 7777                               # 本機的 loopback port
    ssh_opts:
      - "-o"
      - "ProxyCommand=cloudflared access ssh --hostname %h"
      - "-i"
      - "~/.ssh/id_ed25519_serialwrap_bench"
    autossh: true
```

| 欄位 | 型別 | 意義 |
|---|---|---|
| `target` | `user@host` | ssh 目標。**帳號在這裡由你維護**——serialwrap 不推導、也不會代入目前登入使用者。 |
| `remote_socket` | 路徑 | **bench 上**的 daemon socket；取自那台的 `config.yaml`（`socket_path`）或 `serialwrap daemon status` |
| `local_port` | 1–65535 | 隧道在本機落地的 loopback port |
| `ssh_opts` | 字串陣列 | 原樣傳給 ssh，一個 argv 元素一列 |
| `autossh` | 布林 | 斷線時維持 ssh 傳輸存活 |

這份 schema **在結構上就是 provider-neutral**：loader 會拒絕該集合以外的任何欄位，所以寫 `cloudflare:` 或 `tailscale:` 區塊是載入錯誤，不是被靜默忽略的欄位。provider 專屬細節只能經由 `ssh_opts` 抵達 ssh——跟 `--ssh-opt` 同一條規則，只是現在每台 bench 寫一次，不必每條指令重打。

**endpoint 記憶。** `connect` 成功後會把產生的 endpoint 記在 `$XDG_STATE_HOME/serialwrap/benches.state.json`（或 `SERIALWRAP_STATE_DIR`），後續指令才能只寫 `--bench <code>` 而不帶 `--endpoint`。解析優先序是 `--endpoint` > `--socket` > `--bench` > `config.yaml` fallback。尚未 connect 的代號會回明確錯誤，**不會**靜默 fallback 到本機 daemon——那正是會把命令送錯機器的失敗模式。

`serialwrap benches` 列出所有已設定的代號、記住的 endpoint，以及隧道是否還活著：

```json
{"benches":[{"alive":true,"code":"eit-test","endpoint":"tcp://127.0.0.1:7777"}],"ok":true}
```

### 發代號與入列（`tools/`）

兩支腳本把上面那些一次性設定收斂成兩條指令。它們是 **provider-specific，刻意放在 `tools/` 而不是 CLI 裡**——`sw_core` 的介面維持 provider-neutral。

```bash
# 管理端——發一個代號：建 tunnel、設 DNS、打包 bundle、寫 benches.yaml 條目
tools/bench-issue.sh --domain example.com eit-test

# bench 端——消化那個 bundle：裝 cloudflared、佈署 /etc/cloudflared、裝服務、
# sshd 改金鑰限定、追加 controller 公鑰、驗證
sudo tools/bench-enroll.sh --bundle /path/to/handoff/eit-test
```

`bench-issue.sh` 需要 domain（`--domain`，或 `BENCH_ISSUE_DOMAIN`／`SERIALWRAP_BENCH_DOMAIN`），沒給就非零退出。它會產出 `handoff/<code>/`，內含 tunnel 憑證、`config.yml` 與 controller 公鑰——用你信任的管道把這個目錄交給 bench，bench 端就**不需要瀏覽器登入、也拿不到你帳號層級的 `cert.pem`**。

`bench-enroll.sh` 結束前跑兩個檢查點，任一不成立即非零退出：**CP-1** cloudflared journal 出現 `Registered tunnel connection`、**CP-2** 經隧道 self-ssh 成功。它只碰自己的 sshd drop-in（`sshd_config.d/serialwrap-bench-key-only.conf`），而且是 **reload 不是 restart**，所以正在跑這支腳本的那條 ssh 不會把自己切斷；它也不會改動任何既有的 serialwrap 設定。兩支都支援 `--dry-run` 與 `--help`。

### 新 bench 佈署檢查清單

上面幾節是按概念組織的；這一節是同一件事的操作版——「我手上有一台新機器、上面掛著 UART」要做什麼。

**每個網域一次，不是每台一次。** 帳號級憑證只留在管理端，永遠不交給任何 bench。

- [ ] 網域已掛在你的 Cloudflare 帳號下。
- [ ] 管理端跑過一次 `cloudflared tunnel login`，且 `~/.cloudflared/cert.pem` 已存在。瀏覽器那一步**必須選 zone 再按 Authorize**；只登入帳號的話 cloudflared 會一直印 `Waiting for login...`、cert 不會落地。
- [ ] controller 有一組給 bench 用的 ssh 金鑰對（例如 `~/.ssh/id_ed25519_serialwrap_bench`）。

**新 bench 在跑腳本之前要先具備的。** 這些腳本都不做，是 enroll 的前提。

- [ ] Linux、`sshd` 有跑，且可對外出站 443/TCP 與 QUIC/UDP。
- [ ] serialwrap 已安裝且認得到 UART：在 bench 本機 `serialwrap session list` 看得到 COM 為 `READY`。
- [ ] 登入帳號在擁有 daemon socket 的群組內（預設 `dialout`；socket 為 `0660`）。這項不對的話隧道還是建得起來，但 readiness 會停在 `starting`。
- [ ] 有 `sudo` 可供 enroll 腳本使用。
- [ ] **先確認真正的 socket 路徑**：`grep socket_path ~/.config/serialwrap/config.yaml`。issue 腳本預設寫 `/run/serialwrap/serialwrapd.sock`（systemd-system 的位置）；`on-demand` 的 bench 實際是 `/tmp/serialwrap/serialwrapd.sock`，必須自己帶 `--remote-socket`。
- [ ] **監管模式現在就決定。** `on-demand` 沒有 systemd unit、socket 在 `/tmp`，所以重開機後隧道會回來、但 `serialwrapd` 不會——endpoint 會一直是 `SOCKET_ERROR`，直到有人手動起它。若這台 bench 需要無人值守自動恢復，安裝時就要選 systemd 監管模式。

**三條指令。**

- [ ] 管理端：`tools/bench-issue.sh --domain <網域> <code>` → 建 tunnel、設 DNS、產 `handoff/<code>/`、寫入 `benches.yaml` 條目。
- [ ] 用你信任的管道把 `handoff/<code>/` 交給 bench（裡面是那條 tunnel 的憑證）。
- [ ] bench 端：`sudo tools/bench-enroll.sh --bundle <dir>` → 裝 cloudflared、佈署 `/etc/cloudflared`、裝服務、sshd 改金鑰限定、追加 controller 公鑰，最後驗 **CP-1**（journal 出現 `Registered tunnel connection`）與 **CP-2**（經隧道 self-ssh）。任一不成立即非零退出。

**回到 controller 驗收。**

- [ ] `serialwrap connect <code>` → `status: active`
- [ ] `serialwrap --bench <code> session list` → 各 COM 為 `READY`
- [ ] `serialwrap --bench <code> cmd submit --selector COM0 --cmd "uname -a" --source agent:me` → `status: done` 且拿到真實 UART 輸出

**一個值得再講一次的陷阱。** 這台 bench 若已經在跑 Named Tunnel，**絕對不要**在它上面裸跑 `cloudflared tunnel --url …`：它會沿用 `/etc/cloudflared/config.yml`，變成你那條 production tunnel 的第二個 connector，把該 hostname 的流量分走。要用 `--config` 指向空檔，作法見上面的路線 A。

### 隧道管理

```bash
serialwrap remote                   # 列目前所有隧道（status）
serialwrap remote close 7777        # 拆除單一隧道
serialwrap remote close all         # 拆除全部
serialwrap remote stop 7777         # 等同 close
serialwrap remote stop              # 停止全部隧道
```

### `--remote-socket` 硬化（共享 relay 建議必開）

預設 `-R` 在對端開 `127.0.0.1:<port>` 的 TCP loopback bind；relay 若為**多租戶共享主機**，同機其他使用者理論上仍可能連到該 loopback port。加 `--remote-socket /path/to.sock` 後改在對端建 **unix socket**，以檔案權限把關（等同把本機 daemon socket 的 0660 語意延伸到 relay）。在 **relay 類**形狀中，`-R` 與 `-L` 是同一跳的兩端，須成對指定同一路徑；此配對要求**不適用於上面的拓樸二**——該形狀只有 `-L`，指向的是 UART host 自己的 daemon socket，沒有 `-R` 可配對：

```bash
# UART host（-R）
serialwrap remote --remote-socket /tmp/sw-relay.sock tester@RELAY:7777
# agent host（-L，成對）
serialwrap remote -L --remote-socket /tmp/sw-relay.sock tester@RELAY:7777
```

### 安全性與信任邊界

- 隧道讓對端**全權操控 DUT**（`command.submit`、`file.push`、`daemon.stop` 皆可達；daemon 不加 token 驗證，認證完全委由 ssh）。**只用於單租戶／可信 relay**；共享 relay 務必搭配上面的 `--remote-socket`。
- `-R` 的 tcp loopback 模式（未帶 `--remote-socket`）readiness 會借用 ssh master 連線在對端跑 `ss` 驗證遠端 bind 是否**僅 loopback**；查不到、查失敗、或偵測到非 loopback bind（例如對端 sshd 開了 `GatewayPorts` 把 port 暴露到 `0.0.0.0`）一律 **fail-closed** 拒絕並回 `REMOTE_BIND_UNVERIFIED`，同時 teardown 已 spawn 的 ssh 行程，不留下未驗證安全性的暴露隧道。

### 限制與注意事項

- **`BatchMode=yes` 為強制、無法覆寫。** readiness／安全預設 `-o` 置於使用者 `--ssh-opt` **之前**，而 OpenSSH 對同一個 key 取第一個出現的值，因此 `BatchMode`、`ExitOnForwardFailure` 與 `ControlPath` 這組設定是刻意設計成權威、使用者蓋不掉的。後果是**不接受任何互動式認證**：開隧道當下認證就必須已經是非互動的。若 reachability provider 的憑證會過期（例如 Cloudflare Access 的 token），過期時 ssh 會直接失敗且**不會給出有用的診斷訊息**——無人值守情境需改用 service token，或事先完成 refresh。
- `daemon start` **不支援** `--endpoint`（daemon 只能在本機啟動，會回 `REMOTE_NOT_SUPPORTED`）。
- **`file.push` / `file.pull` 的 `local_path` 是 daemon 端（UART host）的路徑**，不是 agent 本機路徑；agent 若要傳輸本機檔案，需先透過 scp/rsync 傳到 UART host，再由 daemon 執行 file transfer。WAL、mirror log 等路徑回傳值同理。
- **native Windows 支援** `serialwrap remote -R/-L`、`connect` 與 `benches`；Windows 使用整棵行程樹終止，且不使用 OpenSSH ControlMaster。可用 `serialwrap remote stop [port|all]` 停止指定隧道；省略參數時停止全部。
- **OD-12 信任邊界**：遠端隧道讓通過 SSH 驗證的使用者取得 DUT 完整控制權。僅部署於單人工作站並使用可信 relay；不得宣稱同使用者隔離。
- 若要做隔離式雙 container 驗證，可直接執行 `./tools/docker/remote_smoke.sh`；完整流程說明在 [`func-test/README.md`](./func-test/README.md) 的 **Remote Support Docker test flow**。

### 手動 `ssh -R` / `-L` 等價（不透過 `serialwrap remote`）

不想用便利層時，也可以照舊手動下 ssh（`serialwrap remote` 內部即產生等價 argv）：

```bash
# -R 等價（expose，於 UART host 執行；免 socat，ssh -R 直接轉發到本機 unix socket）
# socket 路徑為 <run-dir>/serialwrapd.sock（RUN_DIR 預設 $XDG_RUNTIME_DIR/serialwrap，可 SERIALWRAP_SOCKET 覆寫）
ssh -N -R 127.0.0.1:7777:"$XDG_RUNTIME_DIR/serialwrap/serialwrapd.sock" tester@AGENT_OR_RELAY

# -L 等價（connect，relay 情境於 agent host 執行）
ssh -N -L 127.0.0.1:7777:127.0.0.1:7777 tester@RELAY

# agent 端照舊
serialwrap --endpoint tcp://127.0.0.1:7777 session list
```

native Windows（daemon 走 TCP loopback `48700`）手動反向隧道：

```powershell
ssh -N -R 7777:127.0.0.1:48700 user@AGENT_OR_RELAY
```

### Docker smoke test

若要快速驗證目前 repo 的 remote-support 能否跨 container 工作，可直接執行：

```bash
./tools/docker/remote_smoke.sh
```

這個腳本會：

1. build `serialwrap:remote-smoke`
2. 建立隔離 bridge network（不固定 IP、不指定 MAC）
3. 起一個 remote daemon container（內含 fake target + `serialwrapd` + `socat`）
4. 再起一個 client container，驗證 `daemon status` / `session list` / `cmd submit` / `cmd status`

## Event Trigger Engine（Issue #37）

Event Trigger Engine 讓 daemon 持續監聽每個 COM 的 UART RX 行，當輸出符合指定 pattern 時自動 spawn 一個 handler process。

### 規則格式

規則為 JSON 檔（只讀取 `*.json`），儲存在 `~/.serialwrap/events.d/`：

```json
{
  "schema_version": 1,
  "owner": "ops",
  "name": "kernel-panic",
  "kind": "tool",
  "selectors": ["COM0"],
  "pattern": {"kind": "contains", "value": "Kernel panic"},
  "handler": {"exec": ["/usr/local/bin/notify-on-panic", "--selector", "COM0"]},
  "auto_enable_com_on_load": true,
  "max_fires": 3,
  "cooldown_ms": 5000,
  "timeout_ms": 10000
}
```

`rule_id` = `{owner}.{name}`（例：`ops.kernel-panic`）。

### CLI 子命令

```bash
serialwrap event add --file rule.json        # 載入或更新規則
serialwrap event rm ops.kernel-panic         # 刪除規則
serialwrap event list [--selector COM0]      # 列舉規則
serialwrap event show ops.kernel-panic       # 查看單一規則 + counter
serialwrap event enable --selector COM0      # 啟用 COM0 的 matcher
serialwrap event disable --selector COM0     # 停用並清除 counter
serialwrap event status [--selector COM0]    # 查詢 COM matcher 狀態
serialwrap event reset --rule-id ops.kernel-panic   # 清除指定規則 counter
serialwrap event reload                      # 重新掃描 events.d/ 目錄
serialwrap event tail --rule-id ops.kernel-panic -n 20  # 查看最近 fire 記錄
```

> ⚠️ **安全規則**：在 `serialwrap event enable` / `event disable` 之前，**必須先 `serialwrap event status`** 確認當下狀態。若規則設定了 `auto_enable_com_on_load: true`，daemon 重啟後 COM 會自動回到啟用狀態。

### Handler 撰寫守則

由 event engine 觸發的 handler script **必須**：
- 在 `timeout_ms`（預設 10s）內結束；超時會依序收到 SIGTERM（pgid）→ SIGKILL（pgid）
- **不可呼叫 `setsid()`** 或主動 daemonize，否則子進程會脫離 process group，timeout 無法強制終止
- 從 stdin 讀取 JSON payload（含 `selector`、`rule_id`、`matched_text`、`matched_at` 等欄位）
- 以 exit code 0 代表成功，非 0 代表失敗（均記入 events.ndjson）

Handler **建議**：
- 保持冪等性（同一 pattern 可能觸發多次）
- 輸出寫到 syslog 或獨立 log 檔（stdout/stderr 僅保留最後 4 KB）
- 響應 SIGTERM 做 graceful shutdown

Windows（Rust daemon）上 handler 置於 Job Object 內，`shell` 規則以 `cmd.exe /d /s /c` 執行；詳見 `docs/design-event-trigger.md` 的「Windows handler 語意」。

詳細設計請見 [`docs/plan-event-trigger.md`](./docs/plan-event-trigger.md)。

## 延伸閱讀

- 詳細決策與 API 契約：[`docs/serialwrap-spec.md`](./docs/serialwrap-spec.md)

## 安裝

```bash
# 安裝（正式流程）：下載 release bundle、以 SHA256SUMS 驗證後執行 <bundle>/bin/serialwrap setup（額外參數轉給 setup）
./install.sh                     # 最新 release
./install.sh --version 0.4.1     # 指定 release
serialwrap doctor                # 驗證環境
```

- dialout：`sudo usermod -aG dialout $USER`（之後重新登入）。
- **human console 用 `serialwrap-minicom COM0`（`serialwrap setup` 已自動物化到 `~/.local/bin`），不要直接 `minicom -D /dev/ttyUSBx`**（會與 daemon 搶 tty，two-reader）。
- WSL 啟用 systemd：於 `/etc/wsl.conf` 設 `[boot]\nsystemd=true` 後 `wsl --shutdown`（否則 `serialwrap setup` 退回 on-demand）。
- 系統需求、`--bundle` 離線安裝、本機開發安裝與 0.3.x 升級說明見[快速開始](#快速開始)。
- 既有 on-demand TCP 客戶端請用 `serialwrap setup --on-demand` 或 `./install.sh --on-demand` 保存 endpoint；auto 安裝可能切換至 systemd，詳見[適用範圍與限制](docs/setup-tcp-endpoint.md)。

依賴：x86_64、glibc >= 2.39（Ubuntu 24.04 以上）、`/usr/bin/python3.12`（`pyyaml` 已內附於 bundle）；human console 路徑另需 `jq` 與 `minicom`。

## 使用方式

<!-- BEGIN: cli-help marker="serialwrap-help" -->
usage: serialwrap [-h] [--version] [-v] [--socket SOCKET]
                  [--endpoint ENDPOINT] [--bench CODE] [--timeout TIMEOUT_S]
                  [--retries RETRIES]
                  <group> ...

serialwrap client（支援本機 Unix socket 與遠端 endpoint）

options:
  -h, --help           show this help message and exit
  --version            顯示版本與程式碼指紋後離開
  -v, --verbose        提高 CLI trace 詳細度（-v=INFO，-vv=DEBUG；優先於 SERIALWRAP_LOG_LEVEL）
  --socket SOCKET      本機 daemon 的 Unix socket 路徑（未指定時依 config.yaml 與 XDG 執行期目錄解析，可用 SERIALWRAP_RUN_DIR 覆寫）
  --endpoint ENDPOINT  遠端 daemon endpoint，例如 tcp://127.0.0.1:7777（優先於 --socket）
  --bench CODE         使用 connect 記住的 bench 代號解析 endpoint（優先序低於 --endpoint/--socket，高於 config fallback）
  --timeout TIMEOUT_S  RPC timeout 秒數（未指定：一般方法 5.0；長操作 session attach/recover/self-test/console-attach、device release/attach、session clear/bind 自動採固定 45.0 的 floor，#123）
  --retries RETRIES    TIMEOUT／連線失敗時的重試次數，僅作用於冪等唯讀方法白名單（指數退避 0.5s 起、單次上限 5s；預設: 0）

command groups:
  <group>
    daemon             管理 serialwrap daemon（啟動／停止／重啟／狀態）
    device             實體 UART 裝置列舉與 handoff（release／attach）
    session            session 生命週期、探測、recover、console 與 interactive 操作
    alias              session 別名與 by-id 綁定管理
    cmd                提交命令並讀取結果（line／background）
    stream             即時 tail 解析後的文字事件串流
    log                raw／text 日誌 tail（含 timestamp／seq／crc）
    file               透過 UART 推送／拉取檔案
    wal                write-ahead log 匯出／重設／seq 查詢
    mcu                MCU flash pattern 查詢與 flash 端點狀態
    remote             按需開關 ssh 反向隧道，讓遠端 agent 連本機 daemon（-R 預設 expose）
    connect            以 bench 代號建立或拆除 connect 隧道
    benches            列出 benches.yaml 代號與記住的 endpoint/tunnel 狀態
    event              event-trigger 規則註冊與 matcher 控制
    supervision-mode   顯示有效的監管模式（on-demand、systemd-user 或 systemd-system）
    service            透過 systemctl 管理 serialwrap systemd service（systemd 監管模式適用）
    setup              安裝資產並設定監管模式（systemd-user／systemd-system／on-demand）
    doctor             診斷安裝與執行環境（平台感知：Linux 檢 dialout／systemd／by-id 裝置／human console 就緒（serialwrap-minicom／jq／minicom），Windows 檢 pyserial／daemon endpoint／COM 列舉）
    profile            離線 profile regex 診斷（免連 daemon／免碰 UART）
    skill              輸出操作指南（skill）原文到 stdout（--platform windows 為 Windows 操作指南）

examples:
  serialwrap session list
  serialwrap --endpoint tcp://127.0.0.1:7777 session list
  serialwrap --endpoint tcp://127.0.0.1:7777 cmd submit --selector COM0 --cmd 'uname -a'
<!-- END: cli-help marker="serialwrap-help" -->

### 子命令 help（R-16 同步管控）

`serialwrap daemon --help`：

<!-- BEGIN: cli-help marker="serialwrap-daemon-help" -->
usage: serialwrap daemon [-h] <command> ...

管理 serialwrap daemon 行程：啟動、停止、重啟與查詢執行狀態。

positional arguments:
  <command>
    start     啟動 daemon（--foreground 可前景執行；systemd 模式重導 service start）
    stop      停止執行中的 daemon
    restart   重啟 daemon（systemd 模式重導 service restart）
    status    顯示 daemon 狀態（pid／sessions／devices／log 路徑／多開偵測 multi_open）

options:
  -h, --help  show this help message and exit
<!-- END: cli-help marker="serialwrap-daemon-help" -->

`serialwrap session --help`：

<!-- BEGIN: cli-help marker="serialwrap-session-help" -->
usage: serialwrap session [-h] <command> ...

管理 session：列舉與綁定、健康探測（self-test）、recover、console 與 interactive lease、capture
log。

positional arguments:
  <command>
    list              列出所有 session 及其狀態
    clear             清除 session（detach 後會自動 re-attach；交接外部請改用 device release）
    bind              把 session 綁定到指定裝置 by-id
    pin               把 device 釘到指定 profile（最高優先，繞過偵測）
    unpin             解除 device 的 profile pin（保留 sticky）
    attach            將 session attach 到裝置並建立 bridge
    self-test         探測 session 健康度，回報 classification 與 recommended_action
    activity          顯示 session 的 RX／TX／state 活動
    recover           重建 bridge 修復不健康的 session（TARGET_UNRESPONSIVE 時用這個，非
                      device attach）
    console-attach    附加一個 console reader 到 session
    console-detach    卸除指定的 console reader
    console-list      列出 session 上的 console readers
    interactive-open  開啟 interactive lease（給全螢幕互動程式用）
    interactive-send  送出按鍵／資料到 interactive lease
    interactive-status
                      讀取 interactive lease 目前畫面與狀態
    interactive-close
                      關閉 interactive lease
    log-start         開始該 session 的 capture log
    log-stop          停止該 session 的 capture log
    log-status        查詢該 session 的 capture log 狀態

options:
  -h, --help          show this help message and exit
<!-- END: cli-help marker="serialwrap-session-help" -->

`serialwrap device --help`：

<!-- BEGIN: cli-help marker="serialwrap-device-help" -->
usage: serialwrap device [-h] <command> ...

管理實體 UART 裝置：列舉裝置，以及把 raw device 暫時交給外部工具獨佔再收回。

positional arguments:
  <command>
    list      列出實體 UART 裝置（real_path 與 by-id）
    release   釋放 raw 裝置給外部工具獨佔（如 MCU 燒錄），進入 RELEASED 不自動搶回
    attach    收回先前 release 的裝置並重建 console（--force 只略過開檔前預檢，不會搶占已識別的外部持有者）

options:
  -h, --help  show this help message and exit
<!-- END: cli-help marker="serialwrap-device-help" -->

`serialwrap remote --help`：

<!-- BEGIN: cli-help marker="serialwrap-remote-help" -->
usage: serialwrap remote [-h] [-R] [-L] [--autossh] [--local LOCAL]
                         [--remote-socket REMOTE_SOCKET]
                         [--ready-timeout READY_TIMEOUT] [--ssh-opt SSH_OPT]
                         [words ...]

serialwrap remote：外包系統 ssh 建立 -R（expose，把本機 daemon 推到對端）／-L（connect，relay 情境把對端 port 拉回本機 loopback）隧道，background 常駐。
  serialwrap remote user@host:7777        # -R 預設：expose 本機 daemon
  serialwrap remote -L user@relay:7777    # connect（relay/雙 NAT）
  serialwrap remote                        # 列目前隧道（status）
  serialwrap remote close 7777|all         # 拆除
  serialwrap remote stop [port|all]        # close 的別名，省略時拆除全部
安全：只透過 ssh-tunnel、單租戶/可信 relay 或 --remote-socket；不可對網路直接開放。

positional arguments:
  words                 [user@]host:port ｜ status ｜ close/stop [port|all]

options:
  -h, --help            show this help message and exit
  -R                    reverse/expose（預設）
  -L                    forward/connect（relay）
  --autossh             以 autossh 斷線自動重連
  --local LOCAL         -L 本機 loopback port（預設=對端 port）
  --remote-socket REMOTE_SOCKET
                        硬化：-R 建遠端 unix socket／-L 連該 socket（共享 relay 建議）
  --ready-timeout READY_TIMEOUT
                        readiness 確認上限秒數（逾時回 starting）
  --ssh-opt SSH_OPT     透傳額外 ssh 參數（可重複），如 --ssh-opt=-p --ssh-opt=2222
<!-- END: cli-help marker="serialwrap-remote-help" -->

```bash
# 啟動 daemon（on-demand 模式手動啟動；systemd 模式下此命令會自動 route 到 service start）
# 經 serialwrap setup 後 profiles 已在 XDG 設定目錄，daemon 預設即可讀取，無需 --profile-dir
# on-demand 模式重複執行為冪等：已有健康 daemon 時回 already_running、不另起行程
serialwrap daemon start

# 查看 session 列表
serialwrap session list

# 綁定裝置
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<target-by-id>

# 附加 console
serialwrap session attach --selector COM0
```

## 版本

目前版本請見 [`VERSION`](./VERSION) 檔案。版本歷程請見 [`CHANGELOG.md`](./CHANGELOG.md)。
