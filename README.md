> **Fact:** `serialwrap` 是 UART / device-session raw physical evidence 的唯一 authority，負責 real-device ownership、single-writer arbitration、WAL 與 recovery semantics。

# serialwrap

> **[English](#english)** ｜ **[繁體中文](#繁體中文)**

![serialwrap — many AI agents and a human console share one UART, arbitrated and collision-free](brag-output/brag.gif)

**One UART. Many masters. Zero collisions.** · [▶ full clip with sound／含聲音完整版](brag-output/brag.mp4) · [single-agent pilot report／單 agent 實測報告](docs/images/pilot-report.png)

**Architecture／架構圖：[interactive architecture site／互動式架構網站（GitHub Pages）](https://hamanpaul.github.io/serialwrap/architecture/architecture.html)** — overview plus 13 feature pages with a navigation bar／總覽＋13 個功能頁與導覽列。

---

## English

![serialwrap overview — from raw TTY to a managed, shareable UART broker, with human-in-the-loop collaboration and full state/WAL traceability](docs/images/serialwrap-en.png)

`serialwrap` is a broker that lets several AI agents and several human consoles
share one UART. The `serialwrapd` daemon is the only process that opens the real
device; the `serialwrap` CLI and the `serialwrap-minicom` wrapper are thin
clients of its RPC. Writes are serialized, every console sees the same raw
output, command results are captured, all traffic goes to a WAL, and nothing is
injected into the target's input stream.

**Architecture:** the [interactive architecture site](https://hamanpaul.github.io/serialwrap/architecture/architecture.html)
(GitHub Pages: overview, 13 feature pages, navigation bar). The same pages are in
the repository as [docs/architecture/architecture.html](docs/architecture/architecture.html)
(GitHub shows the HTML source; download it and open it in a browser), with sources
and rebuild notes in [docs/architecture/README.md](docs/architecture/README.md).

### Core features

- The target UART receives only raw commands or keystrokes; no begin/end markers are injected.
- One writer per UART: the arbiter queues foreground commands, so agent and human writes never interleave.
- Several human consoles can attach to one COM session and see the same raw RX stream.
- Three command modes: `line`, `background`, and `interactive`.
- `session self-test` and `session recover` classify and repair missing devices, TTY rebinding, stale bridges, unresponsive targets, and login states.
- Always-on `raw.wal.ndjson` and `raw.mirror.log` keep auditable UART evidence.
- External flashers get the raw device through `device release` / `device attach`, or through the `/dev/ttyMCU` flash endpoint on Linux/WSL.
- Runs on Linux/WSL and Windows; `serialwrap remote` lets an agent on another machine reach the daemon over SSH.
- In a single-agent pilot on an Orange Pi 3 (n=1, directional only), the raw-tty run took about 2.1× the wall-clock time and 2.3× the generated tokens of the serialwrap run.

## Install

### Linux

Requirements: x86_64, glibc >= 2.39 (Ubuntu 24.04 or later), and
`/usr/bin/python3.12`. The daemon is the Rust `serialwrapd`, but the current
bundle still ships a Python runtime that runs this interpreter, so `install.sh`
checks it. A later bundle whose manifest marks the Python daemon as removed does
not need it, and `install.sh` skips the check for that bundle only. Since 0.5.3 the bundle's `py/bin/python3` is a small launcher script
for the host's `/usr/bin/python3.12` instead of a copy of the interpreter; if
that interpreter is missing, the launcher prints one line telling you to install
`python3.12` and exits non-zero. You also need `curl` or `wget` to download the
release, plus `jq` and `minicom` for human consoles. PyYAML is in the bundle.
Since 0.5.3 each Linux release ships both `.tar.xz` and `.tar.gz` with the same
files: `install.sh` downloads the `.tar.xz` when `xz` is installed and the
`.tar.gz` otherwise, and checks either one against `SHA256SUMS`.

```bash
git clone https://github.com/hamanpaul/serialwrap && cd serialwrap
./install.sh                     # latest release: download, verify SHA256SUMS, run bin/serialwrap setup
./install.sh --version 0.4.1     # a specific release
serialwrap doctor                # check the environment
sudo usermod -aG dialout "$USER" # serial device access (log in again afterwards)
```

- Arguments after `--`, and unknown options such as `--user` or `--on-demand`, are passed to `serialwrap setup`. Setup picks systemd supervision when systemd is available and on-demand otherwise. On WSL, enable systemd in `/etc/wsl.conf` and run `wsl --shutdown`.
- Offline: `./install.sh --bundle serialwrap-<version>-linux-x86_64.tar.xz` (or `.tar.gz`; an unpacked bundle directory also works). A `.tar.xz` needs `xz`. `--bundle` does not check `SHA256SUMS`, so verify the file yourself.
- Third-party licenses: every bundle ships `THIRD-PARTY-LICENSES.txt` in the version root, listing each linked Rust package with its version, license and full license text.
- From a checkout: `scripts/rust/mkbundle.sh --release-bundle --profile release --out /tmp/sw-bundle && ./install.sh --bundle /tmp/sw-bundle`. A bare `./install.sh` installs the published release, not the checkout.
- Configuration is read from `SERIALWRAP_CONFIG`, then `~/.config/serialwrap/config.yaml`, then `/etc/serialwrap/config.yaml`. Unix sockets use mode `0660`; set `SERIALWRAP_SOCKET_GROUP` to choose the socket group.
- Lifecycle: `serialwrap daemon restart` restarts without two readers (`service restart` under systemd). `serialwrap supervision-mode set <MODE>` switches between `on-demand`, `systemd-user`, `systemd-system`, `windows-task`, and `windows-service`. `serialwrap setup --rollback` restores the previous bundle.
- If you already have an on-demand TCP client, keep its endpoint with `serialwrap setup --on-demand`; see [setup and TCP endpoints](docs/setup-tcp-endpoint.md).

#### Upgrading from 0.3.x (pipx)

Run the new `install.sh` directly; no pipx step is needed. You can upgrade
while the 0.3.x daemon is still running by passing the current supervision
mode explicitly (`--user`, `--system --with-sudo`, or `--on-demand`). Stopping
first with `serialwrap daemon stop` is also fine, but setup does not start a
daemon that was already stopped: start it with `serialwrap service start`
(systemd) or `serialwrap daemon start` (on-demand), then run
`serialwrap doctor`. Setup takes over the `~/.local/bin/serialwrap` and
`serialwrapd` entries and keeps `config.yaml`, profiles and `state.json`.
What happens to an old pipx install depends on the version you install. For
releases without the Python daemon (1.0.0 and later), `install.sh` removes the
pipx `serialwrap` package after setup succeeds, and only that package. It keeps
the package and prints the reason when the entries do not yet point to the new
version, when a process still uses the old install, or when it cannot confirm
what the directory is. Your configuration, state, WAL, other pipx packages and
the previous bundle version are not touched. For 0.5.x and earlier it only
prints a hint that you may run `pipx uninstall serialwrap`.

To see which build the daemon runs: `serialwrap --version` prints a code
fingerprint, `serialwrap daemon status` reports the fingerprint the running
daemon loaded (`code_fingerprint`), and `serialwrap doctor` warns when they
differ (`daemon_code_current`). See [spec §8.7](docs/serialwrap-spec.md).

- Before upgrading, close every interactive console attached through serialwrap. While a session is busy, `setup` refuses with `SESSION_BUSY` and lists each busy session with its cause and a suggested action.

### Windows release bundle (zip)

Releases also carry `serialwrap-<version>-windows-x86_64.zip` (Rust CLI and
daemon, plus a private CPython runtime, so no system Python is needed). The zip
is not code-signed. It includes the signed com0com 3.0.0.0 files as an optional
component; setup leaves it uninstalled by default. In PowerShell:

```powershell
(Get-FileHash .\serialwrap-<version>-windows-x86_64.zip -Algorithm SHA256).Hash.ToLower()   # compare with SHA256SUMS
Expand-Archive .\serialwrap-<version>-windows-x86_64.zip -DestinationPath $env:TEMP\swinst
& $env:TEMP\swinst\serialwrap-<version>-windows-x86_64\versions\<version>\bin\serialwrap.exe setup --on-demand
serialwrap.exe doctor            # install root: %LOCALAPPDATA%\Programs\serialwrap (add its bin\ to PATH)
```

- `setup --windows-task` selects Task Scheduler supervision; it needs no administrator rights.
- By default the daemon listens on `tcp://127.0.0.1:48700`. Each session's human console is a loopback Telnet listener (`console_endpoint` in `session list`) that you open with TeraTerm or PuTTY.
- Install the optional driver with `serialwrap setup --with-com0com`; only the helper requests UAC elevation. serialwrap uses it only when you configure `windows.serial_console` in `config.yaml`: the daemon then exposes a DUT's human console on one end of a virtual COM pair, so a terminal can attach in Serial mode instead of Telnet. Installing the driver alone changes nothing; the Windows guide below covers the setting. It remains experimental while HVCI Spike 1 checks are incomplete. The bundle includes the GPLv2 license, the SourceForge source link, provenance details, and a written source offer.
- Full procedure: [Windows installation, update, and rollback](docs/rust-refactor/deploy/windows-install-update-rollback.md). `serialwrap.exe skill --platform windows` prints the Windows operating guide.

- On Windows, `setup` and updates put the install root's `bin` first in the User PATH and keep the original value in `<install-root>\user-path-original.json`; `setup --rollback` leaves PATH unchanged.
- Windows `setup` probes the local RPC port first. If the built-in `48700` cannot bind, it picks a free port in `48701`–`49151` and saves it to `socket_path`; a port you set yourself is never changed.

### com0com serial console (Rust 0.5.3, issue 393)

Install the optional driver with `serialwrap setup --with-com0com`. In an administrator PowerShell, use the bundle helper to create a **console-only** pair, separate from the DUT pair COM20:COM21:

```powershell
& '<bundle>\bin\sw-com0com-helper.exe' install --pair CNCA0=COM22,CNCB0=COM23 --physical-port COM3
```

`COM3` identifies the physical DUT; this command does not open it. The optional `--physical-port` sets COM22's FriendlyName to `c0c-COM3` and COM23's to `c0c-swrap-COM22-COM3`. Updating names requires administrator rights. Failure only warns and does not affect the pair or daemon; the daemon never writes the registry.

Set this in `config.yaml`, then restart the daemon:

```yaml
windows:
  serial_console:
    COM3: {console_port: COM22, peer_port: COM23}
```

The daemon exclusively holds **COM22**. Open **COM23 in Serial mode** in Tera Term or PuTTY; do not open COM22 or the DUT directly. The console port opens only while its matching session is connected. It stays open when the peer is absent or closes. A write timeout without progress discards this console's display; new output is retried, without replaying discarded content. UART, WAL and other consoles remain independent. A real device I/O error closes the handle and retries after 1, 2, 4, 8, 16 and then 30 seconds. Success resets the delay. Explicit console removal, session termination and daemon shutdown cancel retries and release the handle.

Removing the DUT releases the console handle and cancels pending or in-flight reopen attempts; the next bridge adoption enables it again. Configuration names are resolved using identities confirmed by the same device scan, so `COM20` and `\\.\COM20` can match each other. Rebinding to an alias of the same board still closes the old hub and creates a new hub with the same pair; a different board uses its own pair. Ambiguous names or conflicting pairs are rejected with a WARNING.

`serialwrap session list` and `serialwrap session console-list --selector COM0` expose `serial_console` with `transport: com0com`, `console_port`, `peer_port`, `connected` and `error`. Console rows also identify transport and peer; failed opens retain their reason. Opens, closes and reopens log at INFO; open failures log at WARNING, with identical errors suppressed until recovery.

If setupc says a COM number is **reserved in ComDB / logged as in use**, enable “Show hidden devices” in Device Manager and check whether an active or offline device owns it. Prefer unused numbers and update the configuration accordingly. Only an administrator who has confirmed that an old device is retired should remove its hidden entry or release its reservation. Do not force a number, edit ComDB directly or remove an active port. The helper preserves setupc stdout and stderr for diagnosis.

## Usage

```bash
serialwrap daemon status
serialwrap session list
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<target-by-id>
serialwrap session attach --selector COM0
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
serialwrap cmd status --cmd-id <cmd_id>
serialwrap-minicom COM0          # human console through the broker
```

- Do not open the tty directly (`minicom -D /dev/ttyUSBx`): while the daemon holds the device it keeps an exclusive lock, so a direct open fails or fights the daemon for the tty. Use `serialwrap-minicom` or `session console-attach`, or hand the device to an external tool with `device release`.
- Bind with `/dev/serial/by-id/` paths. When several boards use the same USB-serial chip, they share a by-id value; use `/dev/serial/by-path/` instead. Never bind `/dev/ttyUSB*`.
- `serialwrap skill` prints the full agent operating guide. Every command group has `--help`; the main ones are reproduced under [CLI help](#cli-help命令說明).

`serialwrap daemon reload` (Rust 0.5.3, issue 182) rereads the profile YAML directory selected when the daemon started; it does not reread `config.yaml`. Parsing and validation finish before the catalog is swapped. Errors name the file or conflicting session and retain the old catalog. Reload sends no UART bytes and preserves existing connections, leases, human consoles, captures, background commands, and RELEASED/FLASHING sessions. The main use is applying template edits without disconnecting sessions. A new target is accepted only while its board is absent from the device table (including known aliases and physical paths), no session or dynamic reservation owns its device or COM, and its alias is unassigned, including persistent assignments to offline devices. It starts DETACHED without presence; later hotplug follows the existing path. Any conflict rejects the entire reload. For an online board, use `session pin` plus `session clear` to apply another template, or restart the daemon to activate the new target; these operations interrupt the affected connections. During a multi-target swap, `alias.list` may briefly show only some new aliases (known Low limitation). Named profile lists accepted at startup are accepted on reload. New settings apply on that session's next `clear` or attach/recover without a connection; `clear` interrupts that session. Fallback is detected again and a match is rematerialized even when the template name is unchanged; retries retain holder prechecks and force options. Pins resolve by name even when the name is unchanged, detected/sticky profiles remain materialized, and YAML targets retain their COM/device owner. Target deletion, identity changes, duplicate owners, or claiming another session's device reject the whole reload. `daemon status` reports `profile_generation`, `profile_loaded_at`, and `profile_refs` (`path`, `mtime_ns`, SHA-256 `digest`) from startup onward. Older daemons return a clear upgrade message and exit 2.

Reload and alias assignment are serialized, preserving existing offline assignments and valid automatic aliases. While any session has applied a detected template but has neither committed its bridge nor declared attach failure, reload returns PROFILE_RELOAD_CONFLICT with the COM and a request to retry after detection completes; the catalog and generation remain unchanged. The window check and catalog swap share the ownership lock. Commit, failure, cancellation, session removal, and actor exit close the window. A generation change before rematerialization still restarts detection with the new catalog; a miss retains the original fallback.

### Fixed TCP console ports (Rust 0.5.3, issue 280)

To keep a saved Tera Term connection usable, set physical device IDs in `config.yaml` (Windows IDs are physical COM names, independent of session COM numbers):

```yaml
windows:
  console_ports:
    COM20: 5020
```

Ports must be integers from 1024 through 65535. Invalid entries, every entry sharing a duplicate port, and entries equal to the daemon RPC port are ignored with a WARNING and reported by `doctor`. Unconfigured devices keep random ports. TCP consoles bind only to `127.0.0.1`; Windows uses an exclusive bind; accepted sockets use zero linger, so disconnecting a console may send a TCP reset and discard unsent console output, allowing immediate port reuse on shutdown. If the requested port is occupied or reserved by the system, the session falls back to a random port and logs one WARNING. `session list` exposes `console_port_configured`, `console_port_fallback`, and `console_port_error` (null on success); `doctor` reports the failure reason and actual endpoint. Use `console_endpoint` as the connection address. The diagnostic field `console_port_endpoint` reports the retained listener address even after device release, when `console_endpoint` is null. If both the configured and random binds fail, the diagnostic endpoint is null and the reason contains both failures; a later successful attach updates the diagnostics.

The listener belongs to the same session and the same `device_by_id`: reattach, clear, and template changes retain its port, including a fallback port. Existing clients keep their session ownership across clear; connections made during reattach belong to that same listener and cannot write to a retired bridge. As in 0.5.2, changing `device_by_id` with `session bind` disconnects every console, clears the client list and primary, and closes the listener. The new device receives a fresh hub with an independent RX channel, so the retired hub cannot receive its output. Bind waits up to two seconds for the old listener and clients to close; on timeout it logs one WARNING and succeeds while the old hub finishes closing. Session listing remains responsive. The next attach applies the new device's port setting; if the same fixed port remains occupied after this wait, it falls back to a random port. Names confirmed by the same device scan (for example `COM20` and `\\.\COM20`) resolve the same configured port; switching between those names still disconnects and reconnects. Ambiguous names are ignored with a WARNING explaining why. Session listing reads an immutable device-specific diagnostic snapshot without waiting for the hub; it never adds another device's diagnostics to a row, and omits diagnostics if their version changed during the query. Removing the session or stopping the daemon closes its listener. Changes to `config.yaml` require a daemon restart; `daemon reload` reads profiles only. Python 0.4.x is unchanged.

## Key concepts

### Sessions

- States: `DETACHED → ATTACHING → ATTACHED → READY`, plus `RECOVERING`, `RELEASED` (device handed to an external tool), and `FLASHING` (the MCU flash endpoint is bridging a flasher).
- `ATTACHED`: the bridge is up and human consoles can attach (to watch boot logs or log in by hand), but agent commands are not accepted yet. `READY`: agent commands are accepted; command-capable profiles get there after a usable prompt and a `ready_probe` round trip.
- A `platform=passthrough` session never logs in or probes. It moves to `READY` after 30 seconds without RX, and because it may never print a prompt, pass `--completion-regex` to every `cmd submit`.
- Profiles live in `profiles/*.yaml` (`defaults`, `profiles`, `targets`). Selection order is `pin > sticky > dynamic detection > others-template fallback`, applied again on every attach.

- Give a dynamic session a stable name with `serialwrap alias set --session-id <id> --alias <name>`, or bind a name to a device with `serialwrap alias assign --by-id <by-id> --alias <name>`. A by-id alias wins over a session alias, which wins over the automatic `<template>+<n>` name; the name survives daemon restarts. Names that look like `COM<n>` are reserved.

### Commands

- `line` is for commands that return to a prompt (`cmd submit`, then `cmd status`). `background` is for commands that return a prompt early but keep printing (read with `cmd result-tail`). `interactive` drives full-screen or key-driven programs through a lease (`session interactive-open`, `interactive-send`, `interactive-close`).
- `--source agent:<name>` names the caller and decides what happens on a command timeout; `system` is reserved.
- `--completion-regex` waits for a command-specific marker on consoles without a reliable prompt; see [command completion](docs/command-completion.md).

- For Rust non-passthrough `line`/`background` commands without `--completion-regex`, prompt completion may be heuristic. A regex matching only the final symbol can return `done` with `partial=true`, retaining the whole final line. Human input in flight remains protected. See [completion rules and examples](docs/command-completion.md).
- The TX-boundary echo rule is an assumption, not proof: a non-echoing device whose first output line equals the command, or asynchronous data arriving after TX with that exact text, can lose that line from stdout. Prompt evidence requires a complete same-line prefix with a provable real line start. A new prompt that does not match the profile regex can time out.
- From Rust 0.5.2 (BC-30, issue 363) the product waits for the quiet period Q described in the next bullet; 0.5.1 used Q = 0 and completed as soon as a matching prompt was judged. When a console logs continuously with gaps shorter than Q, the quiet period never elapses, so a starvation cap C applies: 500 ms, but never less than 2Q, counted from the publication of the first qualified prompt candidate after the command TX (later candidates do not restart it). The first acceptable snapshot after that is judged as if Q were 0, and its decision META carries the reason `quiet_starved`. C is not configurable. Known costs: every ordinary command waits Q longer than in 0.5.1; under continuous logging each command takes about C longer, and the result is usually `done` with `partial=true` and with the log lines that followed the prompt in stdout; a command whose deadline comes before the cap still ends at its deadline, so allow the command time plus C in the timeout; and on a console that logs continuously, the first command after a half-typed line was cleared with Ctrl-U may wait for its full deadline (send Ctrl-C and wait for the prompt instead). If the console stays quiet for a full Q without a qualified candidate and the output ends in a complete line, the count for C starts over with the next candidate. Q and C apply only to the completion of agent `line` commands: in 0.5.2 the human arbitration gate and `pending_human` still settle at the moment RX is published, so prompt-shaped lines in a human's output can still open the gate early.
- For ordinary profile-prompt agent `line` commands, a matching prompt is only a candidate: completion waits until at least Q has passed since the command TX finished or the last nonempty raw RX or data publication, whichever is later. New RX or publication restarts the wait; the command deadline wins over it. `Q_ns = 50_000_000 + floor(64 × bits_per_character × 1_000_000_000 / baud)` with saturating arithmetic, where bits per character are 1 start + data bits + parity bit (0 or 1) + integer stop bits; a zero or unavailable baud makes the second term 0 (Q = 50 ms). At 8N1, Q is 55,555,555 ns at 115200, 66,666,666 ns at 38400 and 116,666,666 ns at 9600. Q is computed from the session's UART profile once per connection generation. The fixed 50 ms covers observed host delay; 64 represents a maximum USB packet in bytes. These two constants are owner-approved trial values and are not configurable (no profile, CLI, RPC or environment setting). `background`, `--completion-regex`, login/ready probe, self-test, recover, file transfer, passthrough, interactive and reboot do not wait for Q or C.
- If the deadline arrives before Q has elapsed while a qualified candidate is still present (even if the console is in the middle of a log line at that moment), the command returns `PROMPT_TIMEOUT` with `partial=true` and `recovery_action=NONE`, sends no rescue key and leaves the session `READY`; with no candidate, or one that later output has overturned, the original recovery still applies. When no human signal is present, a prompt followed only by complete lines can also complete after Q or the cap C (a middle candidate): a known literal is removed alone and the following lines stay in stdout, while a regex-only match keeps the candidate line and everything after it; the result is `done` with `partial=true` and no prompt evidence is learned.
- A command that prints prompt-shaped output mid-way (for example `cat`) can still finish early with `done`, as in 0.4.x and rc.1, and slightly more often than rc.1: a prompt-shaped line followed only by complete lines completes even when it is not the last line (`done`, `partial=true`) (`partial` depends on the candidate kind, and stays `true` when RX after the TX was lost or an unproven command-like prefix was kept); inspect the decision META and the raw log. From 0.5.2 this needs a pause of at least Q after the prompt-shaped line, or output that keeps streaming for longer than C. A command that was aborted (`command.cancel`, detach, release, stop) never gets a decision META afterwards, and its stale waiter does not learn prompt evidence. The existing profile stores stop bits as an integer, so 1.5 stop bits cannot be represented (YAML `1.5` is truncated on load, only seen with 5 data bits); Q uses the loaded integer.
- The constants are based on about 17.6 minutes of continuous output under high load on one Windows host, using CP210x at 115200 and CH340 at 38400. CH340 at 115200, FTDI, and Linux/WSL usbip paths were not measured. Windows-native COM and physical-UART timing are not yet verified.
- To investigate, find the `command_prompt_decision` META by `cmd_id` in paged WAL records; inspect RX records in `(wal_after_seq, wal_through_seq]` for that COM. RX records do not carry the command ID. The reason `tx_boundary_echo_assumed` marks use of the echo assumption, and `quiet_starved` marks adoption by the starvation cap; from 0.5.2 the META of `line` commands also records `quiet_required_ns` (the Q used), the anchor and decision times, `candidate_position` (`tail`/`middle`) and `decision_kind` (`completed`/`deadline`). WAL writes can fail, rotation requires archived records, and secrets may be masked; raw output is not guaranteed complete. See [WAL lookup](docs/command-completion.md#wal-查證).
- A `background` capture stays open while its command runs and closes `quiet_window_s` after the later of completion and the last RX; reading it with `cmd result-tail` does not change that timing.

For chained or self-rebooting commands such as `firstboot -y && reboot` or
`sysupgrade`, use `cmd submit --expect-reboot`; see [explicit reboot](docs/expect-reboot.md).

Since Rust 0.5.3 (BC-50), `session list` always includes every registered session in session ID order. All actors share one three-second query deadline starting after the shared console-holder scan; the scan has its own existing timing. Identity and alias stay fixed to that request's registration snapshot; an actor reply from a different profile or binding is not used. An actor that does not reply keeps its row with `stale: true` and `stale_reason: "actor_unresponsive"`: identity comes from the manager, non-null runtime fields show their last known values, and unknown nullable fields are `null`. A matching committed release record retains `released_by`, `released_at`, and `released_reason`. `serialwrap-minicom` skips stale rows for automatic selection, waiting, and reconnection; an explicit stale selector reports that it is unresponsive. Background result lookup keeps owner priority and skips unresponsive non-owners. Treat the entire stale row as unknown, even if its last known state says `READY` or `RELEASED`; it cannot prove that a session is idle or safe to flash or update. Healthy rows omit both stale fields, and the CLI forwards the JSON unchanged. The default five-second client timeout leaves time for the fallback reply. `health.status` counts all registered sessions; `doctor` does not list individual sessions. Safety checks requiring every actor to reply still fail closed. Python 0.4.x is unchanged.

### Human consoles

- The first human console on an `ATTACHED` or `READY` session gets raw interactive ownership, so arrow keys, Tab, and escape sequences work as in plain minicom. Later consoles use the line buffer.
- When an agent submits a command, the daemon suspends the human raw mode, runs the command, then resumes the console and replays the keys typed meanwhile. The agent does not wait for the human to quit minicom.
- Human arbitration gate (Rust 0.5.2+, BC-27, issue 364; Python 0.4.x has no gate; passthrough sessions are not gated): when the raw owner console (or its DeferredBuffer replay) sends a line terminator that the UART accepts (an unknown write result counts as accepted), a human line is in flight until a prompt candidate from the batch-0 classifier arrives after that TX. Meanwhile every agent command (`line`, `background`, `--completion-regex`, `--expect-reboot`) stays queued (`accepted`, `started_at=null`, no TX) while the human's raw keys still go out immediately; when the line ends the queue resumes in normal arbiter order and the command timeout starts only after its own TX. If the line is still in flight at `min(last human TX + 10 s, first blocked + 60 s)`, the command ends with `error`/`SESSION_BUSY` and `detail={"reason":"human_line_in_flight"}`; a command submitted after the human has been idle for 10 s gets `pending_human` right away instead (see the next item). `session.self_test`, `file.push`, `file.pull` and `session.interactive_open` return `SESSION_BUSY` with the same `detail` right away (once the line is stuck, `session.interactive_open` is let through; see the next item). `SESSION_BUSY` with `reason=human_line_in_flight` means a human command has not returned to its prompt yet: retry later; for `vi`/`top`-style programs that never print a prompt, `serialwrap session recover` clears the in-flight line. Each command that waited gets one `command_human_arbitration` WAL META (catalog revision 14). Known limitations: a prompt-shaped line in the middle of human output (for example from `cat`) opens the gate early, and split type-ahead (another Enter while a line is in flight) opens the gate at the first prompt candidate. See [command completion](docs/command-completion.md#human-行在途時的-agent-命令).
- Stuck human line, SESSION_PENDING (Rust 0.5.2+, BC-27, issue 364; Python 0.4.x does not have it): when a human line is in flight, the last human TX is known, and the human has sent nothing for at least 10 s (for example the human left `vi` or `top` open), a newly submitted `line`, `background`, `--completion-regex` or `--expect-reboot` command is neither run nor queued. `command.submit` returns `ok:true`, `status:"pending_human"` and `detail={"reason":"human_line_stuck","idle_s":<seconds>,"recommended_action":"resolve_human_line"}`; the command record ends with the same status and `detail` (`started_at=null`, `done_at` at submit time, no TX). `pending_human` is terminal: it never runs, does not use a queue slot, and `command.cancel` returns `CMD_NOT_CANCELABLE` as for a `done` command. Commands that were already waiting are not converted and still end with `SESSION_BUSY` at their deadline. Trusted human sources and passthrough sessions never get `pending_human`, and a line whose last human TX is unknown is not stuck. `session.self_test`, `file.push` and `file.pull` still return `SESSION_BUSY` with `reason=human_line_in_flight`. `session.interactive_open` is let through: once the line is stuck (the last human input is at least 10 s old) it soft-preempts the human console right away and grants the lease (`soft_preempted:true`), even if the human typed within the last 60 s. Without a human line in flight, the existing 60 s human-activity protection is unchanged: while the human console is the raw owner and has typed within the last 60 s, `session.interactive_open` returns `SESSION_INTERACTIVE_BUSY`. Keys sent with `interactive-send` neither open a human line nor reset the 10 s idle time. To resolve, open a lease with `serialwrap session interactive-open`, send keys such as Ctrl-Z or `:q` plus Enter with `interactive-send` until the board is back at its prompt (the prompt ends the human line), then `interactive-close`; or run `serialwrap session recover`; or have the human return to the console and exit the program. Then resubmit. `serialwrap cmd submit` exits with code `2` for `pending_human` (stdout unchanged). Each `pending_human` command writes one `command_human_arbitration` WAL META with `outcome=pending`. See [command completion](docs/command-completion.md#human-行卡住時的-agent-命令pending_human).
- Half-typed line (issue 264, BC-27): in raw mode a half-typed line the human has not yet submitted is already on the board. With Python 0.4.x the agent's command is still appended to it and the board runs both as one line (the command may even report `done`); press Enter or Ctrl-U before letting the agent send a command. From Rust 0.5.2 the gate above stops this: while such a half line is in flight (non-passthrough), agent commands wait, expire, get `pending_human` or `SESSION_BUSY` under exactly the same rules as for an in-flight human line. The half line ends on Enter, on Ctrl-U (immediately), on the prompt that follows a Ctrl-C, on the reset events that clear human lines, and, for keys typed while a program was running (for example `q` in `less`), 200 ms after that program's prompt unless the shell redisplays the typed text after the prompt. When a stuck half line is all that is left, open a lease and send Ctrl-U with `interactive-send` (or Ctrl-C and wait for the prompt). Known limitations: (1) deleting every character with backspace, or recalling history with the arrow keys, still counts as a half line in flight, so press Enter or Ctrl-U; (2) if the human types the first part of the next line while a command is running and that shell does not redisplay it after the prompt, the agent's command can still be appended to it; (3) replies the terminal sends automatically (for example a cursor-position report) count as human keys. See [command completion](docs/command-completion.md#human-行在途時的-agent-命令).
- Orphaned console input (Rust 0.5.2+, BC-28, issue 355; Python 0.4.x still deletes it silently): if a console goes offline (disconnect, `session.console_detach`, reap or prune) while its keys are held in the DeferredBuffer during an agent command, the complete lines (up to the last CR or LF) are still sent at the original replay point as `human:<original client_id>`, while a trailing fragment, input not sent within 30 s, or input invalidated by a context change (BC-02 invalidation points or a connection change) is dropped with one WARNING and one `console_input_rejected` WAL META that carries no input content. See [command completion](docs/command-completion.md#human-行在途時的-agent-命令).

### Device handoff and MCU firmware

- `serialwrap device release` hands the raw device to an external tool; the session becomes `RELEASED` and is not reclaimed automatically. `serialwrap device attach` takes it back.
- `device release` waits up to 3 seconds for the bridge to drain. On timeout it returns `DRAIN_STALLED`, which is not retryable, and the session stays `RECOVERING`: poll `session list` until it shows `RELEASED` before the tool opens the device.
- Since 0.5.3 (issue 329), `device release` keeps the POSIX PTY consoles that a program such as minicom still has open and closes only the unused ones. While any console is open, the primary console is kept too, so the `session list` vtty stays the same even when only the console attached by `serialwrap-minicom` is open; the response then adds `retained_consoles`, and `closed_consoles` counts only the closed ones. While `RELEASED`, minicom stays connected without UART data, shows one line saying who released the device and why, and everything typed there is discarded and never sent to the board, even after reclaim. `device attach` reuses the same PTY, shows one line when the console is usable again, and gives the human raw control back to the same console. Windows TCP consoles are still closed. A daemon restart always changes the PTY: `serialwrap-minicom` then stops the minicom it started, prints the reason, and connects to the new vtty when the session is usable (it exits non-zero after 60 seconds, `SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`). Python 0.4.x still closes every console on release.
- Linux/WSL also provides the flash endpoint `<run-dir>/dev/ttyMCU`. The daemon stays the only reader of the device, finds the MCU line with the flasher's own sync bytes, bridges it, and restores the session afterwards (`serialwrap mcu patterns`, `serialwrap mcu status`). Windows uses `device release` / `device attach` instead.

### Diagnostics and recovery

- `serialwrap session self-test --selector COM0` classifies the session (`OK`, `DEVICE_MISSING`, `TARGET_UNRESPONSIVE`, `LOGIN_REQUIRED`, `AUTOBOOT_QUIET`, ...) and returns a `recommended_action`; see [self-test](docs/self-test.md). `serialwrap session recover --selector COM0` re-probes, sends control keys, or re-attaches. Since 0.5.2 (issue 362), when the RPC returns `ok:true` but the session did not reach `READY` (`recovered:false`, `action=REATTACH`, or `released:true`), the CLI exits with code `2`; `platform=passthrough` sessions keep exit code `0` for every `ok:true` response.
- When a session does not reach `READY`, read `last_error` and `last_error_detail` (in `session list` and in attach or recover errors) before retrying. Do not blindly retry values that need a human, such as `CREDENTIALS_UNRESOLVED` or `BOOTLOADER_STUCK` (since 0.5.3 a board stopped at a bootloader prompt is never judged `READY`; see the self-test `BOOTLOADER` classification).
- **Where the credentials file goes:** a relative `env_file` in a profile is resolved against the daemon's profile directory, not your own config directory (`/etc/serialwrap/profiles/` for a systemd-system install, `~/.config/serialwrap/profiles/` for an XDG install).
- `serialwrap doctor` checks the installation. `serialwrap daemon status` also reports a second daemon or tty holder on the same machine (`multi_open`).

- If the first login or readiness check fails in an approved way, the session stays `ATTACHED` with its bridge and `last_error`. Attach a human console to finish the login by hand, then run `session recover` (without `--force`) to reach `READY`. Keys you type while a login is running are sent once `READY` is confirmed. See [login-failure console recovery](docs/login-failure-console-recovery.md).
- Login on a console that keeps printing logs (Rust 0.5.2+, issue 361): a prompt followed by a log line is still recognized when the two arrive in separate reads. If they arrive in one read on the same line, the login step can still time out; the daemon then retries on its own after `max(30 s, timeout_s)` without waiting for the console to go quiet, at most 3 times in a row. This retry does not apply while `last_error` is `RX_FLOOD` (20,000 bytes or more received within 10 seconds), or while a human line or half-typed line is still open: wait until the console has been quiet for 3 seconds, or run `session recover`. After a manual login, a prompt hidden by a log on the same line leaves the human line open, so run `session recover` yourself. A loose `prompt_regex` can match in the middle of a log line. See the login section of [the spec](docs/serialwrap-spec.md).
- After a brief USB disconnect (`ATTACH_FAILED:FileNotFoundError`), a detached session retries the attach up to 10 times while the device is still listed.
- `transport_health` reports `rx_quiet` (60 seconds without RX) and `stall_suspected` (no RX 10 seconds after a confirmed TX); `session self-test` then returns `TRANSPORT_STALL`. This is only a suspicion and sends no bytes.
- A probe that got no RX at all since attach leaves `PROMPT_UNAVAILABLE` with a wiring and baud checklist in `last_error_detail`. A profile with `console_unlock_env` but no secret can still reach `READY` when the shell prompt is already visible.

#### U-Boot autoboot protection (boot quiet window, #130)

After a reboot command or a boot banner, the daemon stops automatic probes for
up to 180 seconds so that a stray byte cannot interrupt U-Boot autoboot. Agent
commands may get a retryable `AUTOBOOT_QUIET` until `READY` is confirmed again.

### Logs and WAL

- `raw.wal.ndjson` (authoritative) and `raw.mirror.log` default to `~/.local/state/serialwrap/wal/`. Query them with `serialwrap log tail-text` and the `wal` group.
- WAL file permissions (Rust 0.5.3+): `raw.wal.ndjson`, `raw.mirror.log` and rotated-in new files are readable and writable only by the owner (POSIX `0600`, set at creation regardless of umask or default ACLs; Windows: a protected DACL with only the current user, `SYSTEM` and `Administrators`), because the WAL records every byte sent to the console, including passwords typed at a login prompt. **Other accounts can no longer read the WAL directly; use `serialwrap wal export`.** Existing files are tightened in place when the daemon opens them (content and inode unchanged; already rotated archives are left alone). If tightening fails the daemon keeps writing and logs one WARNING per daemon lifetime. On POSIX a path that is itself a symlink, FIFO or directory is refused through the existing WAL open-failure handling; a WAL *directory* that is a symlink still works. On Windows, if the open that can tighten permissions is denied, the daemon falls back to the 0.5.2 open and keeps writing (counted as a tightening failure). Known limitation: `wal reset` before the first append after an upgrade archives a not-yet-opened current file with its original permissions. WAL format, rotation, reads, `wal export` and `wal reset` are unchanged. Python 0.4.x is unchanged.
- `serialwrap session log-start` / `log-stop` capture plain RX text to `~/b-log/<COM>_<YYMMDD>-<HHMMSS>.log`.
- Spool files (Rust 0.5.3+): background-command captures and completed-command output larger than 1024 bytes are kept on disk under `<state_dir>/spool/` (default `~/.local/state/serialwrap/spool/`, or `<wal_dir>/spool/` when the WAL directory is moved elsewhere; directory 0700, files 0600, named `swsp-*.spool`); memory keeps only an index and the part not yet written. `command.result_tail` and `command.get` return the same bytes as before. A file is deleted when its capture or command record is evicted (64 captures / 4 MiB characters per capture / 512 command records) or its session goes away, and all of them when the daemon stops; leftovers from a killed daemon are removed at the next start (not when the next start is an older version without spool files, 0.5.2 or earlier or Python, or uses a different state directory). `wal reset` and `session clear` do not delete them (the captures stay readable, as before). If the directory cannot be used or a write fails, the content stays in memory with the same limits and one WARNING per capture; a failed read returns an RPC error instead of empty output. A second daemon sharing the same state directory keeps everything in memory and never touches the directory.

- Set the top-level `wal_dir` in `config.yaml` to move the WAL to another directory for every launch mode. `serialwrap daemon status` and `serialwrap doctor` show the live path.
- Passwords are not written to the WAL in plain text: auto-login and console-unlock secrets, and lines typed at a password prompt, are recorded as length-only META, and their echo is masked. For manual password echo, five seconds is a monotonic threshold: the mask can close only after the same reader observes an idle result. Non-empty RX stays masked, so continuous data can extend masking beyond five seconds. The masking rules and limits are in BC-16 (`contracts/behavior_changes.yaml`).

### Remote support

`serialwrap remote` runs the system `ssh` in the background to expose the local
daemon (`-R`, the default) or to pull a remote one back (`-L`, for relays and
double NAT). `serialwrap remote` lists the tunnels, and
`serialwrap remote stop [port|all]` removes them. Reachability (LAN, VPN, jump host, Cloudflare,
Tailscale) comes from your network, not from serialwrap. A tunnel gives full DUT
control to whoever passes SSH authentication, so use it only on single-user
workstations and trusted relays (OD-12).

#### Worked example: Cloudflare as the reachability provider

The bench runs only `cloudflared`; the agent side uses `serialwrap remote -L`
with a `cloudflared access ssh` ProxyCommand. Step by step: [previous README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#實例以-cloudflare-當-reachability-provider雙-nat不自養-relay).

#### Bench codes: `connect <code>` instead of the long line

`serialwrap connect <code>` opens the tunnel for a bench listed in
`~/.config/serialwrap/benches.yaml`, `serialwrap --bench <code> ...` addresses it,
and `serialwrap benches` lists the codes. Details: [previous README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#bench-代號用-connect-code-取代那條長指令).

On WSL/Linux, `serialwrap connect 'sw1:…'` or `serialwrap connect --code-stdin` starts a private temporary bench. Use the returned `share-…` alias with `--bench` for `session list`, `cmd submit` and `cmd status`; `benches` shows its state. `serialwrap connect <share-alias> --close` disconnects the local proxy. Network failures never fall back to the local daemon or replay a submit. The independent `serialwrap-share-client` helper ships in the Linux release bundle beside the CLI. See [Share one UART](docs/share.md).

On Windows, `serialwrap share COM5 --profile prpl-template` shares that one COM port. An isolated daemon opens only the selected port, the public entry is verified first, and only then is a one-time code printed; the code is valid for five minutes. Without `--profile` the remote side can only watch. The local console stays at one `telnet://127.0.0.1:<port>` URL for the whole share, so Tera Term can watch at the same time. `serialwrap share status` shows the state. Ctrl+C or `serialwrap share stop` revokes access before releasing the COM port; add `--keep-log <file>` or `--discard-log` to choose what happens to the RX log. `serialwrap-share.exe` ships in the Windows release bundle; the pinned `cloudflared.exe` is downloaded separately and checked against its SHA-256. Without an installation, copy the one-line PowerShell command from the release page (0.5.3 or later): it verifies every download before running anything, needs no administrator rights, and removes its files afterwards. How to share, connect and stop, and what the guest can do, is on one page: [Share one UART](docs/share.md). Native Windows and public-tunnel verification is still pending.

#### Issuing and enrolling a bench (`tools/`)

`tools/bench-issue.sh` issues a code on the management side and
`tools/bench-enroll.sh` enrolls the bench. Details: [previous README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#發代號與入列tools).

### Sharing USB adapters between Windows and WSL (Rust 0.5.3, issue 322)

Set `windows.exclude_usb` in the Windows daemon's `config.yaml` to reserve adapters for WSL even when their COM numbers change:

```yaml
windows:
  exclude_usb:
    - vid_pid: "10c4:ea60"
      serial: "ADAPTER_SERIAL"
    # A location-only rule is also supported:
    - location: "Port_#0002.Hub_#0001"
```

Each entry requires at least one of `vid_pid` (`VVVV:PPPP`), `serial`, or `location`. All fields within an entry must match; entries are alternatives, and values are case insensitive. A VID:PID-only entry excludes every matching adapter. Invalid entries are ignored individually with a WARNING, and `doctor` lists them in `usb_warnings`. Restart the Windows daemon after editing this setting. No setting preserves existing automatic takeover. USB identity is read from Enum USB/FTDIBUS only when a new COM appears; a COM disappearing clears its cache. Unknown identity (permission denial, non-USB, or conflicting registry instances) keeps automatic takeover and is listed in `doctor.usb_unknown` within its `devices` check. Unknown serial/location cannot match a rule requiring that field. `location` matches registry `LocationInformation`; a generated CH340 instance is not a serial number. FTDI serials are verified against the USB parent rather than guessed from a channel suffix.

USB identity lookup first checks the currently present PnP instances; historical `PortName` entries for offline adapters cannot identify the current COM device. If that check fails, identity stays unknown and automatic takeover continues under U4.

Use `session list`'s optional `usb` object (`vid_pid`, `instance`, `serial`, `location`) and the `doctor` devices check's `usb_devices` to compare managed adapters with `usbipd list`. Non-Windows output omits these fields.

If a different board takes over the same COM number (the set of present USB devices changes), the next scan re-identifies it and applies the rules. Restart the Windows daemon only after changing `exclude_usb` itself.

1. Give the adapter to WSL: on Windows, run `serialwrap device release --selector <Windows-session>` while Windows still owns it, add its exclusion and restart the Windows daemon, then run `usbipd attach --wsl --busid <BUSID>`. If Windows already excludes it and has no session, the release step is unnecessary.
2. Return it to Windows: run `usbipd detach --busid <BUSID>`, remove its exclusion if present and restart the Windows daemon, then run `serialwrap device attach --selector <Windows-session>` for the retained RELEASED session. A newly discovered adapter can be taken over automatically instead. Use each daemon's session selector; it need not equal the physical Windows COM number.

Native Windows registry behavior, physical replugging and usbipd handoff have not been verified on real hardware yet; so far they are covered by fake-registry tests and cross compilation only.

### Other features

- `serialwrap file push` / `file pull` move files over the UART in checksummed base64 chunks; see [file transfer](docs/design-file-transfer.md).
  - `file pull` timeout (Rust 0.5.3+, BC-46): `--chunk-timeout` (default `max(profile timeout_s, 30)` seconds) is how long the pull may go **without progress**, not a total limit. Only base64 content lines of this pull and its begin/end markers count as progress; kernel logs, prompt redraws and other output do not. A pull that stalls times out N seconds after its last progress with `TRANSFER_TIMEOUT`, so a 256 KiB or 1 MiB pull at 115200 baud completes. Without `--timeout`, the CLI waits for the daemon reply (up to 630 seconds: the daemon's 600-second file.* reply cap plus 30 seconds); with `--timeout` it uses your value. The receive phase also stops at a total cap of `max(N, 600)` seconds after the pull command is sent, even while progress continues, so a source that never ends or periodic base64-like output cannot keep it waiting forever; a pull that needs longer (roughly 5 MiB at 115200 baud with the default N) fails with `TRANSFER_TIMEOUT` and writes no local file, after the caller has already received the daemon's internal timeout at its 600-second file.* reply cap. Python 0.4.x is unchanged.
- `serialwrap event add --file rule.json` runs a bounded handler when an RX line matches a JSON rule; see [event triggers](docs/design-event-trigger.md).

- Rust 0.5.3 (SC-43, issue 233): `session_event` rules notify on `transport_stall` and `transport_recovered`. Each stall is notified once across retries and daemon restarts; receiving bytes rearms the next stall. Use `serialwrap event test --selector COM0 --event transport_stall` to preview matching rule IDs without running a handler, and `event list` to inspect registered rules. Existing RX rules are unchanged. Version 0.5.2 rejects this new kind on add and skips such files on load with a rule error; keep these files separate when downgrading.
- On Linux, explicitly run `serialwrap device usb-reset --selector COM0`. The CLI reads the current session and resolves by-id → tty → USB busid, checks usage, then rechecks that identity immediately before writing `authorized` 0 then 1 in the same process. The daemon only notifies and has no USB reset RPC. READY or FLASHING, foreground/background commands, a lease, an open primary human console, other ports on the same USB device (including unbound ports), or external tty holders require `--force`; refusals list the affected ports and sessions. Force never bypasses identity checks. Reset requires a local Unix socket: the kernel peer PID, PID/mount/user namespaces and root/device/sysfs mounts must match the CLI host; TCP and forwarded bench endpoints are refused, even on loopback. Run the command on the daemon host. A reported attached tty must match the current by-id device both initially and immediately before writing. Holder detection compares inode/device identity, so another name for the same tty still blocks reset. Permission denial returns `USB_RESET_PERMISSION_DENIED` and a complete `sudo /absolute/path/serialwrap --socket <current endpoint> device usb-reset --selector COM0` command (with `--force` only if supplied), with no write or automatic elevation. A sudo retry repeats every check. Non-Linux, non-USB, missing by-id and unreadable sysfs fail without guessing. The CLI waits up to 15 seconds for the same by-id to re-enumerate, then reports `reenumerated`, `session_state` and `last_error`; it reports recovery only after `TRANSPORT_STALL` clears. Otherwise it returns nonzero, “已重置，session 尚未恢復”, and a next step. It never attaches a session. Each notification keeps the enable decision made when first queued by the actor, including recovery queued behind a STALL whose persistence failed; and actor feedback uses the immediate queue. Hardware reset and real re-enumeration have not been verified on real hardware yet; a board swap in the milliseconds between the final check and write is a known limit. See [the SC-43 specification](docs/serialwrap-spec.md#87-stall-通知與明確-usb-重置sc-43issue-233).


### Stop diagnostics (issue 228)

RX STALL (`TRANSPORT_STALL`) is a suspicion based on missing RX after TX; it does not prove a kernel fault. A stop stuck in D state is a separate problem: WSL2 USB/IP may leave a process waiting in tty close (`usb_kill_urb`), even after SIGKILL. Userspace cannot cure that wait. The 0.5.x daemon explicitly closes UARTs within its existing five-second budget and reports unfinished sessions with exit 1; this does not guarantee that the kernel will let the process exit.

After a failed supervised stop, `service stop` and routed `daemon stop` add optional `stop_diagnostics`: state, wait location and SIGKILL evidence. `doctor` reports D with pending SIGKILL as a stuck residual process separately from ordinary multiple instances. Missing information is unknown; a zombie or a process disappearing during the read is reported stopped. No additional signals or waits are introduced. On-demand `daemon stop` still returns its RPC acknowledgement without waiting for exit. Pending SIGKILL proves it was sent; its absence does not prove it was never sent. Systemd diagnostics select the actual unit and manager scope from proc cgroups, including units whose ExecStart has no arguments; an explicit `--socket` does not select another daemon. PID start time is checked before and after the snapshot: reuse means the original process stopped, while an unverifiable identity is reported as unknown.

See [recovery steps](docs/serialwrap-spec.md#停止診斷與復原issue-228): distinguish RX STALL recovery from stuck-stop recovery, verify USB re-enumeration after Windows-side `usbipd detach` / `attach`, and use `wsl --shutdown` only after saving work: it stops **all WSL distributions**. Real USB/IP faults, physical recovery and native Windows have not been tested on real hardware yet; this change is verified using fake proc contents only.

### Testing

The additive pytest-bdd pilot (issue 270) lives in `tests/bdd/`; install its
dependencies with `python3 -m pip install ".[test]"` and run
`python3 -m pytest -q tests/bdd/`. Generated `.feature` files use capability
tags (`posix_pty`, `process_rpc`, `posix_only`), so existing `-m` selectors apply.
Regenerate them with `python3 -m tools.bdd_pilot`; `--check` verifies YAML sync.
Shared steps in `tools/bdd_steps.py` reuse the existing func-test runner and
harness in bridge mode. See [the writing guide](docs/regression-plugin.md#pytest-bdd-試點issue-270).
Existing tests and nodeids remain unchanged until after 1.0.0.

- `python3 -m pytest -q tests/` is the reference test run.
- Real-hardware stability suite: `python3 -m realhw --tier p0,p1`; see the [checklist](docs/func-test/realhw-stability-checklist.md).

#### TestPilot regression suite (#155)

Bugs that only reproduce on real hardware are kept as cases in the TestPilot
plugin `serialwrap_regression` (`regression/`). Run it with
`testpilot run serialwrap_regression`; setup, the destructive-case gate, and the
case↔issue table are in [docs/regression-plugin.md](docs/regression-plugin.md).
Every report states which daemon was tested (implementation, version, code
fingerprint); set `candidate_bundle` in the testbed to refuse the whole run when
it is not that bundle. Cases that reboot a board pass only if the board's
`boot_id` (or uptime) proves the reboot, and cases that need two boards are
reported as unsupported when the testbed has only one.

## Documentation

Most documents under `docs/` are in Traditional Chinese.

| Topic | Document |
|---|---|
| Specification and API contract | [docs/serialwrap-spec.md](docs/serialwrap-spec.md) |
| Agent operating guide (`serialwrap skill`) | [SKILL.md](sw_core/assets/skill/SKILL.md), [SKILL_WINDOWS.md](sw_core/assets/skill/SKILL_WINDOWS.md) |
| Architecture | [GitHub Pages](https://hamanpaul.github.io/serialwrap/architecture/architecture.html), [docs/architecture/README.md](docs/architecture/README.md) |
| Self-test | [docs/self-test.md](docs/self-test.md) |
| Command completion, explicit reboot | [docs/command-completion.md](docs/command-completion.md), [docs/expect-reboot.md](docs/expect-reboot.md) |
| File transfer, event triggers, heartbeat | [docs/design-file-transfer.md](docs/design-file-transfer.md), [docs/design-event-trigger.md](docs/design-event-trigger.md) ([plan](docs/plan-event-trigger.md)), [docs/design-heartbeat-keepalive.md](docs/design-heartbeat-keepalive.md) |
| Smart4 console lock | [docs/smart4-console-lock.md](docs/smart4-console-lock.md) |
| Setup and TCP endpoints | [docs/setup-tcp-endpoint.md](docs/setup-tcp-endpoint.md) |
| Windows install, update, rollback | [docs/rust-refactor/deploy/windows-install-update-rollback.md](docs/rust-refactor/deploy/windows-install-update-rollback.md) |
| Agent permission model | [docs/rust-refactor/deploy/agent-permission-model.md](docs/rust-refactor/deploy/agent-permission-model.md) |
| Install notes and known issues | [docs/rust-refactor/stage2-release-install.md](docs/rust-refactor/stage2-release-install.md) |
| Login-failure console recovery | [docs/login-failure-console-recovery.md](docs/login-failure-console-recovery.md) |
| Rust refactor specification | [docs/rust-refactor/serialwrap-rust-spec-final.md](docs/rust-refactor/serialwrap-rust-spec-final.md) |
| Contracts governance | [docs/contracts-governance.md](docs/contracts-governance.md) |
| Real-hardware tests | [docs/func-test/realhw-stability-checklist.md](docs/func-test/realhw-stability-checklist.md), [docs/regression-plugin.md](docs/regression-plugin.md) |

**Previous full README:** [README.md at adeae683](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md) is the complete README
as of 0.5.1, with every detail: state and sequence diagrams, profile examples,
diagnostics, Windows, Remote Support walkthroughs, the Rust refactor baseline
comparison, and real-hardware procedures. It is kept for reference only and is
no longer maintained.

## Version

The canonical version is in [`VERSION`](./VERSION), and release history is in
[`CHANGELOG.md`](./CHANGELOG.md). Since 0.5.0 the daemon is the Rust
`serialwrapd` on both Linux and Windows. The 24-hour long-run comparison with the
Python 0.4.1 baseline is in the [previous README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#rust-refactor-baseline-comparison-and-benefits-050).

The GitHub Release page text is generated from the dated `CHANGELOG.md` section (RC pages from `changelog.d/`); a formal tag without that section is not published. See [release notes procedure](docs/rust-refactor/procedures/release-notes.md).

---

## 繁體中文

![serialwrap 總覽——從 raw TTY 到受控共享的 UART broker，human-in-the-loop 協作與完整的狀態／WAL 可追溯](docs/images/serialwrap-tw.png)

`serialwrap` 是讓多個 AI agent 與多個 human console 共用同一條 UART 的 broker。只有 `serialwrapd` daemon 會開啟實體裝置；`serialwrap` CLI 與 `serialwrap-minicom` wrapper 都是它的 RPC 薄客戶端。寫入單一排隊、所有 console 看到同樣的原始輸出、命令結果可擷取、所有流量寫進 WAL，而且不會在 target 的輸入流注入任何東西。

**架構圖：**[互動式架構網站](https://hamanpaul.github.io/serialwrap/architecture/architecture.html)（GitHub Pages：總覽、13 個功能頁、導覽列）。同一組頁面也在 repo 內的 [docs/architecture/architecture.html](docs/architecture/architecture.html)（在 GitHub 上點開只會看到 HTML 原始碼，請下載後以瀏覽器開啟）；來源與重建說明見 [docs/architecture/README.md](docs/architecture/README.md)。

### 核心特性

- target UART 只收到原始命令或按鍵，不注入任何 begin/end marker。
- 每條 UART 只有一個寫入者：arbiter 為前景命令排隊，agent 與 human 的寫入不會交錯。
- 同一個 COM session 可以接多個 human console，大家看到同樣的原始 RX。
- 三種命令模式：`line`、`background`、`interactive`。
- `session self-test` 與 `session recover` 能判別並修復裝置遺失、TTY 重綁、bridge stale、target 無回應與登入狀態。
- 常駐的 `raw.wal.ndjson` 與 `raw.mirror.log` 保存可稽核的 UART 證據。
- 外部燒錄工具可經 `device release`／`device attach` 取得 raw 裝置；Linux/WSL 另有 `/dev/ttyMCU` flash 端點。
- 支援 Linux/WSL 與 Windows；`serialwrap remote` 讓另一台機器上的 agent 經 SSH 連到 daemon。
- 在 Orange Pi 3 的單 agent 實測（n=1，僅供方向參考）中，直接操作 raw tty 的那組花了 serialwrap 那組約 2.1 倍的 wall-clock 時間、2.3 倍的 generated tokens。

## 安裝

### Linux

系統需求：x86_64、glibc >= 2.39（Ubuntu 24.04 以上）、`/usr/bin/python3.12`。daemon 已是 Rust 的 `serialwrapd`，但目前的 bundle 仍內附執行此直譯器的 Python runtime，所以 `install.sh` 會檢查它。之後的 bundle 若在 manifest 標記已移除 Python daemon，就不需要這個直譯器，`install.sh` 只對這種 bundle 略過檢查。自 0.5.3 起，bundle 的 `py/bin/python3` 是執行主機 `/usr/bin/python3.12` 的小型啟動檔，不再內附直譯器複本；主機沒有這個直譯器時，啟動檔會印一行說明請你安裝 `python3.12`，並以非 0 結束。下載 release 需要 `curl` 或 `wget`；human console 另需 `jq` 與 `minicom`。PyYAML 已內附於 bundle。自 0.5.3 起，每個 Linux release 同時提供內容相同的 `.tar.xz` 與 `.tar.gz`：主機有 `xz` 時 `install.sh` 下載 `.tar.xz`，沒有時下載 `.tar.gz`，兩者都以 `SHA256SUMS` 核對。

```bash
git clone https://github.com/hamanpaul/serialwrap && cd serialwrap
./install.sh                     # 最新 release：下載、以 SHA256SUMS 驗證、執行 bin/serialwrap setup
./install.sh --version 0.4.1     # 指定 release
serialwrap doctor                # 檢查環境
sudo usermod -aG dialout "$USER" # 取得序列埠權限（之後重新登入）
```

- `--` 之後的參數，以及 `--user`、`--on-demand` 等未知選項，原樣轉給 `serialwrap setup`。有 systemd 時 setup 選 systemd 監管，否則用 on-demand。WSL 要先在 `/etc/wsl.conf` 啟用 systemd，再執行 `wsl --shutdown`。
- 離線安裝：`./install.sh --bundle serialwrap-<版本>-linux-x86_64.tar.xz`（或 `.tar.gz`；也接受已解開的 bundle 目錄）。`.tar.xz` 需要 `xz`。`--bundle` 不檢查 `SHA256SUMS`，請自行驗證。
- 第三方授權：每個安裝包的版本根都有 `THIRD-PARTY-LICENSES.txt`，逐一列出連結的 Rust 套件、版本、授權與授權全文。
- 從 checkout 安裝：`scripts/rust/mkbundle.sh --release-bundle --profile release --out /tmp/sw-bundle && ./install.sh --bundle /tmp/sw-bundle`。單純 `./install.sh` 裝的是已發佈的 release，不是 checkout。
- 設定讀取順序為 `SERIALWRAP_CONFIG` → `~/.config/serialwrap/config.yaml` → `/etc/serialwrap/config.yaml`。Unix socket 權限為 `0660`，可設定 `SERIALWRAP_SOCKET_GROUP` 指定 socket 群組。
- 生命週期：`serialwrap daemon restart` 重啟時不會出現兩個 reader（systemd 模式等同 `service restart`）。`serialwrap supervision-mode set <MODE>` 在 `on-demand`、`systemd-user`、`systemd-system`、`windows-task`、`windows-service` 之間切換。`serialwrap setup --rollback` 還原上一版 bundle。
- 既有 on-demand TCP 客戶端請用 `serialwrap setup --on-demand` 保留 endpoint，見[setup 與既有 TCP endpoint](docs/setup-tcp-endpoint.md)。
- 舊版 0.3.x（pipx）使用者升級：直接執行新的 `install.sh` 即可，不需 pipx 步驟。可在 0.3.x daemon 仍在執行時升級，並明確帶入目前的監管模式（`--user`、`--system --with-sudo`、`--on-demand`）。先以 `serialwrap daemon stop` 停止再升級亦可，但 setup 不會代為啟動原本已停止的 daemon：請以 `serialwrap service start`（systemd）或 `serialwrap daemon start`（on-demand）啟動後執行 `serialwrap doctor`。setup 會接管 `~/.local/bin/serialwrap` 與 `serialwrapd` 入口，保留 `config.yaml`、profiles 與 `state.json`。舊 pipx 安裝的處理依安裝的版本而定：安裝不含 Python daemon 的版本（1.0.0 起）時，`install.sh` 會在 setup 成功後移除 pipx 的 `serialwrap`，而且只移除這一個套件；入口尚未指向新版本、仍有行程使用舊安裝，或無法確認目錄內容時會保留並說明原因。設定、狀態、WAL、其他 pipx 套件與前一個 bundle 版本都不受影響。安裝 0.5.x 以前的版本只會提示可執行 `pipx uninstall serialwrap`。
- **升級與確認 daemon 跑的是哪份程式碼**：`serialwrap --version` 印出程式碼指紋，`serialwrap daemon status` 的 `code_fingerprint` 是執行中 daemon 載入的指紋，兩者不同時 `serialwrap doctor` 會警告（`daemon_code_current`）。見[規格 §8.7](docs/serialwrap-spec.md)。

- 升級前先關閉所有透過 serialwrap 附加的互動 console。有 session 忙碌時，`setup` 會以 `SESSION_BUSY` 拒絕，並列出每個忙碌 session 的原因與建議處置。

### Windows 發佈 zip（`serialwrap-<版本>-windows-x86_64.zip`）

release 另附 `serialwrap-<版本>-windows-x86_64.zip`（Rust CLI 與 daemon，另含自帶的 CPython runtime，不需系統 Python）。zip 未做程式碼簽署，並內含已簽署的 com0com 3.0.0.0 檔案作為選用元件；setup 預設不安裝。在 PowerShell：

```powershell
(Get-FileHash .\serialwrap-<版本>-windows-x86_64.zip -Algorithm SHA256).Hash.ToLower()   # 與 SHA256SUMS 比對
Expand-Archive .\serialwrap-<版本>-windows-x86_64.zip -DestinationPath $env:TEMP\swinst
& $env:TEMP\swinst\serialwrap-<版本>-windows-x86_64\versions\<版本>\bin\serialwrap.exe setup --on-demand
serialwrap.exe doctor            # 安裝根為 %LOCALAPPDATA%\Programs\serialwrap（把其 bin\ 加入 PATH）
```

- `setup --windows-task` 改用 Task Scheduler 監管，不需要系統管理員權限。
- daemon 預設監聽 `tcp://127.0.0.1:48700`。每個 session 的 human console 是 loopback Telnet listener（`session list` 的 `console_endpoint`），用 TeraTerm 或 PuTTY 連線。
- 以 `serialwrap setup --with-com0com` 安裝這個選用驅動；只有 helper 會要求 UAC 提權。只有在 `config.yaml` 設定 `windows.serial_console` 時 serialwrap 才會使用它：daemon 把某個 DUT 的 human console 開在虛擬序列埠對的一端，終端機可用 Serial 模式連入，不必走 Telnet。只安裝驅動不會改變任何行為；設定方式見下方的 Windows 指南。HVCI Spike 1 尚未完成前仍屬實驗性。bundle 附 GPLv2 授權、SourceForge 原始碼連結、來源資訊與書面原始碼提供聲明。
- 完整程序見 [Windows 安裝、更新與回滾作業指南](docs/rust-refactor/deploy/windows-install-update-rollback.md)。`serialwrap.exe skill --platform windows` 會印出 Windows 操作指南。

- Windows 的 `setup` 與更新會把安裝根的 `bin` 放到使用者 PATH 最前面，原值保存在 `<安裝根>\user-path-original.json`；`setup --rollback` 不會改 PATH。
- Windows `setup` 會先探測本機 RPC 埠。內建的 `48700` 無法 bind 時，改從 `48701`～`49151` 選一個可用埠並寫入 `socket_path`；你自己指定的埠不會被自動更換。

### com0com 序列 console（Rust 0.5.3，issue 393）

`serialwrap setup --with-com0com` 安裝選用驅動；另在系統管理員 PowerShell 以 bundle 的 helper 建立 **console 專用** pair（與 DUT 的 COM20:COM21 分開）：

```powershell
& '<bundle>\bin\sw-com0com-helper.exe' install --pair CNCA0=COM22,CNCB0=COM23 --physical-port COM3
```

`COM3` 是實體 DUT 的識別名稱，這個命令不會開啟它。`--physical-port` 可省略；指定時將 COM22 的 FriendlyName 設成 `c0c-COM3`、COM23 設成 `c0c-swrap-COM22-COM3`。更新名稱需要系統管理員；失敗只警告，不影響 pair 或 daemon。daemon 本身不寫登錄。

在 `config.yaml` 設定，再重新啟動 daemon：

```yaml
windows:
  serial_console:
    COM3: {console_port: COM22, peer_port: COM23}
```

daemon 獨占 **COM22**；人類在 Tera Term／PuTTY 的 **Serial 模式開 COM23**，不要開 COM22 或直接開 DUT。只有連上的對應 session 才會開 console 埠；peer 未開或開後關閉時，daemon 仍持有 COM22。寫入逾時且沒有前進會丟棄該 console 的顯示，之後有新輸出再試，不重播已丟棄內容；UART、WAL 與其他 console 不受影響。真正裝置 I/O 錯誤才關閉並依 1、2、4、8、16、30 秒退避重開；成功歸零，主動移除 console、session 結束或 daemon 停止則取消重開並釋放 handle。

DUT 移除時會釋放 console handle 並取消尚未到期或仍在開啟中的重開；下次 bridge 接上才重新啟用。設定名稱會以同一次裝置掃描確認的同板名稱解析，`COM20` 與 `\\.\COM20` 可互查；同板別名改綁仍關閉舊 hub、建立新 hub 並重開同一 pair，異板只採用新板的 pair。名稱或 pair 有歧義時不開啟並記 WARNING。

`serialwrap session list` 與 `serialwrap session console-list --selector COM0` 的 `serial_console` 提供 `transport: com0com`、`console_port`、`peer_port`、`connected`、`error`；console 列也附 transport 與 peer，沒開成時可從 error 看原因。開啟／關閉／重開記 INFO，開不起來記 WARNING；相同錯誤在恢復前不重複記錄。

若 setupc 回報 COM 號被 **ComDB 保留／logged as in use**，先在裝置管理員開啟「顯示隱藏的裝置」，確認號碼是否仍屬於有效或離線裝置。優先選另一組未占用號碼並同步修改設定；只在確認舊裝置已淘汰後，才由管理員移除其隱藏裝置／解除舊號碼保留。不要強制搶占、直接改寫 ComDB，或移除仍在使用的埠。helper 會保留 setupc stdout／stderr 的原因供判斷。

## 使用方式

```bash
serialwrap daemon status
serialwrap session list
serialwrap session bind --selector COM0 --device-by-id /dev/serial/by-id/<target-by-id>
serialwrap session attach --selector COM0
serialwrap cmd submit --selector COM0 --mode line --source agent:diag --cmd "ifconfig"
serialwrap cmd status --cmd-id <cmd_id>
serialwrap-minicom COM0          # 經 broker 開 human console
```

Rust 0.5.3 起（BC-50），`session list` 一定依 session ID 排序列出所有已登記的 session，所有 actor 在共用的 console 持有者掃描結束後，共用三秒查詢期限；掃描沿用既有計時。身分與 alias 固定取本次登記快照，actor 回覆若已換成另一版 profile 或綁定則不採用。未回應的 actor 保留一列，附 `stale: true` 與 `stale_reason: "actor_unresponsive"`：身分取 manager 資料，非空執行期欄位為最後已知值，未知且可空的欄位為 `null`。同 SID、同裝置且最後狀態為 RELEASED 的已提交紀錄會保留 `released_by`、`released_at` 與 `released_reason`。`serialwrap-minicom` 自動選列、等待與重接均略過 stale 列，明確指定時回報未回應；背景結果查詢保留 owner 優先，但略過未回應的非 owner。整列目前狀態應視為未知，即使最後已知狀態為 `READY` 或 `RELEASED`，也不能據此判為閒置、允許燒錄或更新。正常列不帶這兩個欄位，CLI 原樣轉交 JSON。用戶端預設五秒期限保留了取得 fallback 回覆的時間。`health.status` 計入所有已登記的 session；`doctor` 不逐列顯示 session。需要所有 actor 成功回覆的安全檢查維持失敗時拒絕。Python 0.4.x 不變。

- 不要直接開 tty（`minicom -D /dev/ttyUSBx`）：daemon 持有裝置時會獨占鎖住，直接開啟會失敗或與 daemon 搶 tty。請用 `serialwrap-minicom` 或 `session console-attach`，要交給外部工具則用 `device release`。
- 用 `/dev/serial/by-id/` 路徑綁定。多塊板子用同款 USB-serial 晶片時 by-id 會相同，改用 `/dev/serial/by-path/`。不要綁 `/dev/ttyUSB*`。
- `serialwrap skill` 印出完整的 agent 操作指南。每個命令群組都有 `--help`，主要幾個收錄在[命令說明](#cli-help命令說明)。

`serialwrap daemon reload`（Rust 0.5.3，issue 182）重讀 daemon 啟動時指定的 profile YAML 目錄，不重讀 `config.yaml`。全部解析與驗證成立才交換 catalog；失敗會指出檔案或衝突 session，保留舊設定。reload 零 UART TX，保留現有連線、lease、human console、capture、背景命令與 RELEASED／FLASHING 狀態；主要用途是不斷線套用改過的 template。新增 target 只支援板子尚未插上：裝置表中沒有宣告裝置（含已知別名與實體路徑）、沒有 session 或動態預配擁有該裝置或 COM，且 alias 沒有任何指派（含離線裝置的持久化指派），才建立 DETACHED session，不送 presence；日後插入走既有熱插路徑。任一衝突整批拒絕。在線板要換 template，使用 `session pin`＋`session clear`；要啟用新 target 則重啟 daemon，這些操作會中斷相應連線。一次新增多筆 target 時，交換期間 `alias.list` 可能短暫只看到部分新 alias（已知 Low 限制）。啟動可接受的具名 profile 清單同樣支援 reload。新設定在該 session 下一次 `clear`，或無連線時的 attach／recover 才套用；`clear` 會中斷該 session。fallback 重新偵測且同名命中也重物化，重試保留 holder 預查與 force 選項；pin 按名稱重新解析（同名也更新），detected／sticky 保留既有設定，YAML target 保留原 COM／裝置 owner。刪除 target、改變裝置身分、重複 owner 或占用其他 session 裝置，整次 reload 都會被拒絕。`daemon status` 從啟動起就提供 `profile_generation`、`profile_loaded_at` 與 `profile_refs`（`path`、`mtime_ns`、SHA-256 `digest`）；舊 daemon 會收到明確的升級訊息，exit 2。

重讀與 alias 指派會序列化，既有離線指派及仍有效的自動 alias 不會被覆寫。任一 session 正在暫定偵測窗口（新 template 已重物化，bridge 尚未提交且尚未宣告 attach 失敗）時，整批回 `PROFILE_RELOAD_CONFLICT`；`conflicts` 列出該 COM 與「正在重新偵測 profile，完成後再重讀」，設定與世代不變。窗口檢查與設定交換在同一個 ownership 臨界區；提交、失敗、取消、session 移除或 actor 結束都會關閉窗口，完成後可再重讀。重物化之前若世代已變，依新設定重新偵測；未命中仍保留原 fallback。

### 固定 TCP console 埠（Rust 0.5.3，issue 280）

要保留 Tera Term 儲存的連線，在 `config.yaml` 依實體裝置 by_id 設定（Windows 是實體 COM 名，與 session COM 編號無關）：

```yaml
windows:
  console_ports:
    COM20: 5020
```

port 必須是 1024～65535 的整數。格式錯誤、重複 port 的所有相關筆目、與 daemon RPC port 相同的筆目會被忽略，記 WARNING 並由 `doctor` 指出。未設定的裝置維持隨機 port。TCP console 只綁 `127.0.0.1`，Windows 採獨占綁定；已接受的 socket 使用零 linger，因此 console 關閉時可能送 TCP reset 並丟棄尚未送出的 console 輸出，讓停止後可立即重用埠。指定 port 被占用或系統保留時，該 session 退回隨機 port、只記一次 WARNING。`session list` 提供 `console_port_configured`、`console_port_fallback`、`console_port_error`（成功時為 null）；`doctor` 顯示失敗原因與實際端點。連線地址以 `console_endpoint` 為準。診斷欄位 `console_port_endpoint` 在 device release 後仍提供保留的 listener 地址，此時 `console_endpoint` 維持 null。指定埠與隨機埠都綁不到時，診斷端點為 null，原因包含兩次失敗；後續 attach 成功才更新診斷。

listener 限於同一個 session、同一個 `device_by_id`：重新 attach、clear、換 template 都保留原 port，退回的隨機 port 也保留。clear 前的連線仍屬原 session；重新 attach 期間的新連線也進同一個 listener，不能寫入已退休的 bridge。與 0.5.2 相同，`session bind` 改變 `device_by_id` 會中斷全部 console、清空清單與 primary，並關閉 listener；新裝置使用全新 hub 與獨立 RX 通道，舊 hub 收不到新板輸出。bind 最多等兩秒讓舊 listener 與 clients 關閉；逾時記一次 WARNING 後仍成功，舊 hub 自行收尾，清單查詢照常回應。下次 attach 再依新裝置設定重建；同一固定 port 在等待後仍被占用時退回隨機。同次掃描確認的名稱（例如 `COM20` 與 `\\.\COM20`）可查到相同固定 port；兩個名稱之間改綁仍會斷線重連。名稱有歧義時不採用並以 WARNING 說明原因。清單只短暫讀取屬於該裝置的不可變診斷快照，不等待 hub，也不把另一塊板的診斷放進該列；查詢期間診斷換版時，該次診斷留空。移除 session 或停止 daemon 也會關閉 listener。修改 `config.yaml` 須重啟 daemon；`daemon reload` 只重讀 profiles。Python 0.4.x 不變。

## 關鍵概念

### Session

- 狀態：`DETACHED → ATTACHING → ATTACHED → READY`，另有 `RECOVERING`、`RELEASED`（裝置已交給外部工具）與 `FLASHING`（MCU flash 端點正在橋接燒錄工具）。
- `ATTACHED`：bridge 已建立，human console 可以接上（看開機 log 或手動登入），但還不接受 agent 命令。`READY`：接受 agent 命令；可下命令的 profile 要等到可用的 prompt 與 `ready_probe` 往返成功才會進入。
- `platform=passthrough` 的 session 不登入也不探測，RX 靜默 30 秒後自動升為 `READY`；它可能永遠不印 prompt，所以每次 `cmd submit` 都要帶 `--completion-regex`。
- profile 放在 `profiles/*.yaml`（`defaults`、`profiles`、`targets` 三段）。選擇順序為 `pin > sticky > dynamic detection > others-template fallback`，每次 attach 都重新套用。

- 以 `serialwrap alias set --session-id <id> --alias <名稱>` 為 dynamic session 設定固定名稱，或以 `serialwrap alias assign --by-id <by-id> --alias <名稱>` 把名稱綁到裝置。優先序為 by-id alias > session alias > 自動的 `<template>+<n>` 名稱，daemon 重啟後名稱仍保留。形如 `COM<n>` 的名稱保留不用。

### 命令

- `line` 用於會回到 prompt 的命令（`cmd submit` 後 `cmd status`）。`background` 用於很快回 prompt、之後仍持續輸出的命令（以 `cmd result-tail` 讀取）。`interactive` 透過 lease 操作全螢幕或按鍵驅動的程式（`session interactive-open`、`interactive-send`、`interactive-close`）。
- `--source agent:<name>` 標示呼叫者，也決定命令逾時時的處理方式；`system` 為保留值。
- `--completion-regex` 在沒有可靠 prompt 的 console 上等待命令專屬的完成標記，見[每命令完成條件](docs/command-completion.md)。

- Rust 非 passthrough 的 `line`／`background` 命令未指定 `--completion-regex` 時，prompt 完成判定可能是啟發式。regex 只匹配結尾符號時可回 `done`、`partial=true`，並保留完整尾行；human 輸入在途仍受保護。詳見[完成規則與例子](docs/command-completion.md)。
- TX 邊界 echo 規則是假設，不是證明：裝置不回顯且第一行輸出恰等於命令，或 TX 後到達的非同步資料恰等於命令時，該行可能被從 stdout 剝除。prompt evidence 需要真實行首可證明的完整同行前綴。新 prompt 不符合 profile regex 時可能逾時。
- Rust 0.5.2 起（BC-30，issue 363）產品會等待下一點所述的靜置觀察期 Q；0.5.1 的 Q 為 0，符合的 prompt 在該次判定即完成。console 持續印 log、間隔短於 Q 時，靜置永遠不滿，因此另有飢餓上限 C：500 ms，且不小於 2Q，從命令 TX 之後第一個合格 prompt 候選的發布時刻起算（之後出現的候選不重新起算）。其後第一個可採用的快照照 Q = 0 的分類判定，decision META 帶原因值 `quiet_starved`。C 不可設定。已知代價：一般命令每筆比 0.5.1 多等 Q；持續 log 下每筆約多 C，結果多為 `done`、`partial=true`，stdout 夾帶 prompt 之後的 log 行；期限早於上限的命令仍以期限結算，因此 timeout 要預留命令時間加 C；持續印 log 的 console 上，以 Ctrl-U 清掉半行之後的第一筆命令可能等滿期限（可改送 Ctrl-C 並等 prompt）。console 安靜滿 Q、當時沒有合格候選且輸出停在完整行時，C 改由下一個候選重新起算。Q 與 C 只套用在 agent `line` 命令的完成判定：0.5.2 的人機仲裁閘門與 `pending_human` 仍在 RX 發布當下結案，human 的輸出中出現 prompt 樣式行時仍可能提早開閘。
- 一般 agent `line` 命令使用 profile prompt 時，符合的 prompt 只是候選：須在命令 TX 送完，或最後一次非空 raw RX／資料發布之後（取較晚者）至少靜置 Q 才完成；其間有新 RX 或發布就重新起算，命令期限優先於靜置。`Q_ns = 50_000_000 + floor(64 × 每字元位元數 × 1_000_000_000 / 鮑率)`，採飽和運算；每字元位元數 = 1 起始 + 資料位元 + 同位位元（無為 0、有為 1）+ 整數停止位元；鮑率為 0 或無法取得時第二項為 0（Q = 50 ms）。8N1 在 115200 為 55,555,555 ns、38400 為 66,666,666 ns、9600 為 116,666,666 ns。Q 依 session 的 UART profile 在每個連線世代計算一次。固定的 50 ms 涵蓋觀測到的主機晚讀，64 代表 USB 封包最大位元組數；這兩個常數是擁有者同意試行的值，不可設定（沒有 profile、CLI、RPC 或環境變數設定）。`background`、`--completion-regex`、login／ready probe、self-test、recover、檔案傳輸、passthrough、interactive 與 reboot 不等待 Q，也不等待 C。
- 期限先到、未滿 Q，而合格候選還在時（即使當下 console 正停在半行 log），回 `PROMPT_TIMEOUT`、`partial=true`、`recovery_action=NONE`，不送救援鍵，session 維持 `READY`；沒有候選、或候選已被後續輸出推翻時，仍走原本的 recovery。沒有 human 訊號時，prompt 之後只有完整行的情形也可在滿 Q 或上限 C 後完成（中間候選）：已知字面只移除字面、後續行保留在 stdout；只有 regex 時保留候選行與其後全部內容；結果為 `done`、`partial=true`，不學 prompt evidence。
- `cat` 等命令輸出中途出現 prompt 樣式內容時，仍可能提早回 `done`，與 0.4.x、rc.1 同類，且比 rc.1 略常發生：prompt 樣式行之後全是完整行時，即使不是尾行也會完成（`done`、`partial=true`）（`partial` 視候選種類而定；TX 之後的 RX 有遺失，或保留了未證明的命令樣式前綴時仍為 `true`），可查 decision META 與 raw log。0.5.2 起須在 prompt 樣式行之後停頓至少 Q，或輸出持續超過 C，才會提早完成。已被中止（`command.cancel`、detach、release、stop）的命令之後不會再有 decision META，舊等待者也不學 prompt evidence。現有 profile 的停止位元為整數，無法表示 1.5 stop bits（YAML 的 `1.5` 於載入時被截斷，只見於 5 data bits 的少見設定），Q 用載入後的整數值計算。
- 常數依據是一台 Windows 主機高負載下約 17.6 分鐘連續輸出，晶片為 115200 的 CP210x 與 38400 的 CH340；CH340 在 115200、FTDI 與 Linux／WSL usbip 路徑均未量測。Windows 原生 COM 與實體 UART 的時序尚未驗證。
- 查證時用 `cmd_id` 在分頁 WAL 紀錄中找 `command_prompt_decision` META，再查同一 COM 的 `(wal_after_seq, wal_through_seq]` 範圍內 RX；RX 紀錄本身沒有命令 ID。原因值 `tx_boundary_echo_assumed` 表示採用了 echo 假設，`quiet_starved` 表示以飢餓上限採用；0.5.2 起 `line` 命令的 META 另記該筆使用的 `quiet_required_ns`（Q）、起算與決策時間、`candidate_position`（`tail`／`middle`）與 `decision_kind`（`completed`／`deadline`）。WAL 寫入可能失敗、輪替須查歸檔、秘密可能被遮罩，不能保證原始輸出完整。詳見 [WAL 查證](docs/command-completion.md#wal-查證)。
- `background` 的 capture 在命令執行期間持續開著，於命令完成與最後一筆 RX 兩者較晚者之後再過 `quiet_window_s` 才關閉；用 `cmd result-tail` 讀取不影響這個時間。

會串接重開機或自行重開機的命令（例如 `firstboot -y && reboot`、`sysupgrade`）請用 `cmd submit --expect-reboot`，見[明示 reboot](docs/expect-reboot.md)。

### Human console

- `ATTACHED` 或 `READY` 的 session 上，第一個 human console 取得 raw interactive ownership，方向鍵、Tab 與 escape 序列都和直接開 minicom 一樣。之後加入的 console 走 line buffer。
- agent 送命令時，daemon 暫停 human 的 raw 模式、執行命令，再恢復 console 並補送期間累積的按鍵。agent 不必等 human 關掉 minicom。
- 人機仲裁閘門（Rust 0.5.2 起，BC-27，issue 364；Python 0.4.x 沒有閘門；passthrough session 不設閘門）：raw owner console（或其 DeferredBuffer 回放）送出的行終止符被 UART 接受時（寫入結果不明也算接受），human 行即在途，直到該次 TX 之後出現批 0 分類器的 prompt 候選為止。這段期間所有 agent 命令（`line`、`background`、`--completion-regex`、`--expect-reboot`）留在佇列（`accepted`、`started_at=null`、零 TX），human 的 raw 按鍵照常即時送出；human 行結束後依 arbiter 既有排序繼續，命令期限從自己的 TX 完成後才起算。到 `min(最後一次 human TX + 10 秒, 第一次被擋 + 60 秒)` 仍在途時，命令以 `error`／`SESSION_BUSY` 結束並附 `detail={"reason":"human_line_in_flight"}`；human 超過 10 秒沒有輸入之後才送到的命令改為立即回 `pending_human`（見下一項）。`session.self_test`、`file.push`、`file.pull` 與 `session.interactive_open` 會立即回附同樣 `detail` 的 `SESSION_BUSY`（human 行卡住後 `session.interactive_open` 放行，見下一項）。`SESSION_BUSY` 且 `reason=human_line_in_flight` 表示 human 的命令還沒回到 prompt，請稍後重試；`vi`、`top` 這類不回 prompt 的程式可用 `serialwrap session recover` 清除在途行。每筆等待過的命令寫一筆 `command_human_arbitration` WAL META（catalog revision 14）。已知限制：human 輸出中途出現 prompt 樣式的行（例如 `cat` 印出）會讓閘門提早打開；分次 type-ahead（已有行在途時又按 Enter）在第一個 prompt 候選就打開閘門。詳見[每命令完成條件](docs/command-completion.md#human-行在途時的-agent-命令)。
- human 行卡住（SESSION_PENDING，Rust 0.5.2 起，BC-27，issue 364；Python 0.4.x 沒有）：human 行在途、最後一次 human TX 已知，且 human 已至少 10 秒沒有送出任何輸入時（例如 human 開著 `vi`、`top` 離開），新送到的 `line`、`background`、`--completion-regex` 或 `--expect-reboot` 命令不執行也不排隊。`command.submit` 回 `ok:true`、`status:"pending_human"` 與 `detail={"reason":"human_line_stuck","idle_s":<秒>,"recommended_action":"resolve_human_line"}`；命令紀錄以同樣的 status 與 `detail` 結束（`started_at=null`、`done_at` 為提交當下、零 TX）。`pending_human` 是終態：不會再執行、不占佇列名額，`command.cancel` 與對 `done` 命令一樣回 `CMD_NOT_CANCELABLE`。已在等待的命令不會轉成 `pending_human`，照樣到期回 `SESSION_BUSY`。可信 human 來源與 passthrough session 不會得到 `pending_human`，最後一次 human TX 不明時也不算卡住。`session.self_test`、`file.push` 與 `file.pull` 仍回 `reason=human_line_in_flight` 的 `SESSION_BUSY`。`session.interactive_open` 放行：卡住時（最後一次 human 輸入已達 10 秒）即以 soft preempt 取得 lease（`soft_preempted:true`），即使 human 在 60 秒內有鍵入也一樣。沒有 human 行在途時，60 秒的 human 活躍保護照舊：human console 仍是 raw owner、且 60 秒內有鍵入時，`session.interactive_open` 回 `SESSION_INTERACTIVE_BUSY`。以 `interactive-send` 送出的按鍵不開啟 human 行，也不重計 10 秒的閒置時間。排除方式：以 `serialwrap session interactive-open` 取得 lease，用 `interactive-send` 送 Ctrl-Z、`:q` 加 Enter 等按鍵讓板子回到 prompt（prompt 出現即結束 human 行），再 `interactive-close`；或執行 `serialwrap session recover`；或請 human 回到 console 結束程式。之後重送命令。`serialwrap cmd submit` 收到 `pending_human` 時結束碼為 `2`（stdout 不變）。每筆 `pending_human` 命令寫一筆 `outcome=pending` 的 `command_human_arbitration` WAL META。詳見[每命令完成條件](docs/command-completion.md#human-行卡住時的-agent-命令pending_human)。
- 半行（issue 264，BC-27）：raw 模式下 human 已打、尚未按 Enter 的半行早已送到板端。Python 0.4.x 照舊會讓 agent 的命令接在它後面，被板端當成同一行執行（命令狀態甚至可能回 `done`）；讓 agent 送命令前，請先按 Enter 或用 Ctrl-U 清掉半行。Rust 0.5.2 起由上述閘門擋下：非 passthrough 的 session 有半行在途時，agent 命令的等待、到期、`pending_human` 與 `SESSION_BUSY` 規則與 human 行在途時完全相同。半行在按 Enter、按 Ctrl-U（立即生效）、按 Ctrl-C 後出現 prompt、遇到會把 human 行歸零的事件時結束；程式執行中按的鍵（例如 `less` 裡的 `q`）則在該程式結束、prompt 出現後 200 ms 判定，除非 shell 在 prompt 之後重新顯示了先打好的內容。只剩卡住的半行時，開 lease 用 `interactive-send` 送 Ctrl-U 清行即可（或送 Ctrl-C 並等 prompt）。已知限制：(1) 用退格把字全部刪掉、或按方向鍵叫出歷史命令後，仍算半行在途，要按 Enter 或 Ctrl-U；(2) human 在命令執行時先打了下一行的前半，而該 shell 不會在 prompt 之後重新顯示它時，agent 命令仍可能接在後面；(3) 終端機自動送出的回覆（例如游標位置查詢的回應）也算 human 按鍵。詳見[每命令完成條件](docs/command-completion.md#human-行在途時的-agent-命令)。
- console 離線後的孤兒輸入（Rust 0.5.2 起，BC-28，issue 355；Python 0.4.x 照舊無聲刪除）：agent 命令執行期間按鍵暫存在 DeferredBuffer 的 console 若離線（斷線、`session.console_detach`、reap 或 prune），到最後一個 CR 或 LF 為止的完整行仍在原本的 replay 點以 `human:<原 client_id>` 送出；結尾的殘片、30 秒內未送出的輸入，或因上下文改變（BC-02 失效點或連線改變）而失效的輸入，則丟棄並記錄一筆 WARNING 與一筆不含輸入內容的 `console_input_rejected` WAL META。詳見[每命令完成條件](docs/command-completion.md#human-行在途時的-agent-命令)。

### 裝置交接與 MCU 韌體

- `serialwrap device release` 把 raw 裝置交給外部工具；session 進入 `RELEASED`，不會自動搶回。`serialwrap device attach` 收回。
- `device release` 最多等 3 秒讓 bridge 收尾。逾時回 `DRAIN_STALLED`（不可重試），session 停在 `RECOVERING`：以 `session list` 輪詢到 `RELEASED` 之後，才讓外部工具開啟裝置。
- 0.5.3 起（issue 329），`device release` 保留 minicom 等程式仍開著的 POSIX PTY console，只關閉沒人開著的。只要還有 console 開著，primary console 也一起保留，所以即使只有 `serialwrap-minicom` 自己 attach 的 console 開著，`session list` 的 vtty 也不變；此時回應多一個 `retained_consoles`，`closed_consoles` 只算真的關掉的。`RELEASED` 期間 minicom 不斷線、只是沒有 UART 資料，會顯示一行說明（誰釋出、原因），在其中打的字一律丟棄、收回後也不會送進板子。`device attach` 沿用同一個 PTY，可輸入時顯示一行說明，並把 human 的 raw 操作權交還同一個 console。Windows 的 TCP console 照舊關閉。daemon 重啟時 PTY 必然換號：`serialwrap-minicom` 會結束自己啟動的 minicom、印出原因，session 可用時接上新的 vtty（60 秒內等不到即以非 0 結束，`SERIALWRAP_MINICOM_RECONNECT_TIMEOUT_S`）。Python 0.4.x 照舊在 release 時關閉所有 console。
- Linux/WSL 另有 flash 端點 `<run-dir>/dev/ttyMCU`：daemon 仍是裝置唯一的 reader，用燒錄工具自己的 sync bytes 找出 MCU 線、建立橋接，燒完自動恢復 session（`serialwrap mcu patterns`、`serialwrap mcu status`）。Windows 改用 `device release`／`device attach`。

### 診斷與恢復

- `serialwrap session self-test --selector COM0` 判別 session 狀態（`OK`、`DEVICE_MISSING`、`TARGET_UNRESPONSIVE`、`LOGIN_REQUIRED`、`AUTOBOOT_QUIET` 等）並回 `recommended_action`，見 [Self-test 行為與回應](docs/self-test.md)。`serialwrap session recover --selector COM0` 依序重探、送控制鍵或重新 attach。0.5.2 起（issue 362），RPC 回 `ok:true` 但 session 未進入 `READY`（`recovered:false`、`action=REATTACH` 或 `released:true`）時，CLI 結束碼為 `2`；`platform=passthrough` 的 session 其所有 `ok:true` 回應結束碼維持 `0`。
- session 進不了 `READY` 時，先看 `last_error` 與 `last_error_detail`（`session list` 與 attach／recover 的錯誤回應都有）再決定是否重試。`CREDENTIALS_UNRESOLVED`、`BOOTLOADER_STUCK` 這類要人處理的值不要盲目重試（0.5.3 起板子停在 bootloader prompt 一律不判 `READY`，見 self-test 的 `BOOTLOADER` 分類）。
- **關鍵排查點——帳密檔要放哪**：profile 內的相對 `env_file` 依 daemon 的 profile-dir 解析，不是你自己的設定目錄（systemd-system 安裝為 `/etc/serialwrap/profiles/`，XDG 安裝為 `~/.config/serialwrap/profiles/`）。
- `serialwrap doctor` 檢查安裝。`serialwrap daemon status` 也會回報同機的第二個 daemon 或 tty 持有者（`multi_open`）。

- 初次登入或 readiness 檢查以核准的方式失敗時，session 停在 `ATTACHED`，保留 bridge 與 `last_error`。接上 human console 手動完成登入，再執行不帶 `--force` 的 `session recover` 進入 `READY`。登入進行中打的字，會在 `READY` 確認後才送出。見[登入失敗後的 console 恢復](docs/login-failure-console-recovery.md)。
- 在持續印 log 的 console 上登入（Rust 0.5.2 起，issue 361）：prompt 與緊接的 log 分兩次收到時，仍認得出 prompt。兩者在同一次收到、同一行時，登入步驟仍可能逾時；daemon 會在 `max(30 秒, timeout_s)` 後自動重試，不等 console 安靜，連續最多 3 次。`last_error` 為 `RX_FLOOD`（10 秒內收到 20,000 bytes 以上），或還有 human 行、尚未按 Enter 的半行在途時，不適用這個自動重試：要等 console 安靜 3 秒，或執行 `session recover`。人手動登入後，prompt 若被同一行的 log 蓋住，human 行不會結案，要自行執行 `session recover`。寬鬆的 `prompt_regex` 可能在 log 行的中段命中。見[規格書](docs/serialwrap-spec.md)的登入段落。
- USB 短暫斷線（`ATTACH_FAILED:FileNotFoundError`）後，只要裝置仍在清單中，detached session 會自動重試 attach，最多 10 次。
- `transport_health` 回報 `rx_quiet`（60 秒沒有 RX）與 `stall_suspected`（確認送出的 TX 之後 10 秒沒有 RX）；此時 `session self-test` 回 `TRANSPORT_STALL`。這只是疑似，不會送出任何 byte。
- attach 以來完全沒收到 RX 的 probe 失敗，會維持 `PROMPT_UNAVAILABLE`，並在 `last_error_detail` 附上接線與 baud 的檢查清單。設了 `console_unlock_env` 但缺 secret 的 profile，只要 shell prompt 已經出現，仍可進入 `READY`。

#### U-Boot autoboot 保護（boot quiet window，#130）

送出 reboot 類命令或看到開機 banner 後，daemon 最多 180 秒不送自動 probe，避免任何一個 byte 打斷 U-Boot autoboot。在重新確認 `READY` 之前，agent 命令可能收到可重試的 `AUTOBOOT_QUIET`。

### 日誌與 WAL

- `raw.wal.ndjson`（權威記錄）與 `raw.mirror.log` 預設在 `~/.local/state/serialwrap/wal/`，以 `serialwrap log tail-text` 與 `wal` 群組查詢。
- WAL 檔案權限（Rust 0.5.3 起）：`raw.wal.ndjson`、`raw.mirror.log` 與輪替後的新檔只有擁有者可讀寫（POSIX `0600`，建檔時直接設定、不受 umask 與目錄預設 ACL 影響；Windows 為只含目前使用者、`SYSTEM`、`Administrators` 的受保護 DACL），因為 WAL 記錄 console 上送出的每個位元組，包含在登入提示輸入的密碼。**其他帳號不能再直接讀 WAL，請用 `serialwrap wal export`。** 既有檔案在 daemon 開檔時就地收緊（內容與 inode 不變；已輪替的歸檔檔不追溯）。收緊失敗時照常寫入，整個 daemon 生命週期只記一筆 WARNING。POSIX 上路徑本身是符號連結、FIFO 或目錄時，走既有的 WAL 開檔失敗處理；WAL *目錄*是符號連結則照常可用。Windows 上能收緊權限的開檔被拒絕時，改用 0.5.2 原本的開檔方式照常寫入（記為收緊失敗）。已知限制：升級後尚未追加就執行 `wal reset`，尚未開過的現行檔以原權限歸檔。WAL 格式、輪替、讀取、`wal export`、`wal reset` 不變；Python 0.4.x 不改。
- `serialwrap session log-start`／`log-stop` 把純文字 RX 擷取到 `~/b-log/<COM>_<YYMMDD>-<HHMMSS>.log`。
- 落地檔（Rust 0.5.3 起）：background 命令的擷取內容，以及超過 1024 bytes 的完成命令輸出，放在 `<state_dir>/spool/`（預設 `~/.local/state/serialwrap/spool/`；WAL 目錄改放別處時為 `<wal_dir>/spool/`；目錄 0700、檔案 0600、檔名 `swsp-*.spool`），記憶體只留索引與尚未寫出的部分；`command.result_tail` 與 `command.get` 回傳的內容與修正前逐位元組相同。擷取或命令紀錄被淘汰（最多 64 份擷取、每份 4 MiB 字元、512 筆命令紀錄）或 session 結束時刪除對應的檔，daemon 停止時全部刪除，被強制終止留下的檔由下一次啟動清掉（下一次啟動的是不含落地檔的舊版，0.5.2 以前或 Python，或改用別的 state 目錄時，殘留檔不會自動清掉）。`wal reset` 與 `session clear` 不刪（擷取照舊讀得到）。目錄不可用或寫入失敗時內容留在記憶體、上限不變，每份擷取只記一次 WARNING；讀取失敗回 RPC 錯誤，不回空內容。共用同一個 state 目錄的第二個 daemon 全部留在記憶體、不碰這個目錄。

- 在 `config.yaml` 設定頂層的 `wal_dir`，可讓所有啟動方式都把 WAL 寫到另一個目錄；`serialwrap daemon status` 與 `serialwrap doctor` 會顯示 daemon 實際使用的路徑。
- 密碼不會以明文寫進 WAL：自動登入與 console unlock 的 secret，以及在密碼提示下輸入的那一行，都只記長度 META，回顯也會遮罩。手動密碼回顯的五秒值是單調時鐘門檻；達到門檻後，還要等同一 reader 觀測到讀空才可結束遮罩。非空 RX 會繼續遮罩，因此資料持續到來時，遮罩可能超過五秒。規則與限制見 BC-16（`contracts/behavior_changes.yaml`）。

### Remote Support

`serialwrap remote` 在背景執行系統的 `ssh`，把本機 daemon 推出去（`-R`，預設），或把遠端 daemon 拉回本機（`-L`，用於 relay 與雙 NAT）。`serialwrap remote` 列出隧道，`serialwrap remote stop [port|all]` 拆除。可達性（LAN、VPN、jump host、Cloudflare、Tailscale）由你的網路提供，不是 serialwrap 的職責。通過 SSH 驗證的人即取得 DUT 完整控制權，請只用在單人工作站與可信的 relay（OD-12）。

#### 實例：以 Cloudflare 當 reachability provider（雙 NAT、不自養 relay）

bench 只跑 `cloudflared`；agent 端用 `serialwrap remote -L` 搭配 `cloudflared access ssh` 的 ProxyCommand。逐步說明見[舊版 README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#實例以-cloudflare-當-reachability-provider雙-nat不自養-relay)。

#### bench 代號：用 `connect <code>` 取代那條長指令

`serialwrap connect <code>` 依 `~/.config/serialwrap/benches.yaml` 開啟該 bench 的隧道，`serialwrap --bench <code> ...` 以代號定址，`serialwrap benches` 列出所有代號。細節見[舊版 README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#bench-代號用-connect-code-取代那條長指令)。


WSL／Linux 可用 `serialwrap connect 'sw1:…'` 或 `serialwrap connect --code-stdin` 啟動私有臨時 bench。回傳的 `share-…` 代號可搭配 `--bench` 執行 `session list`、`cmd submit`、`cmd status`；`benches` 顯示狀態。`serialwrap connect <臨時代號> --close` 中斷本機代理。網路失敗不會改連本機 daemon，也不重送 submit。獨立的 `serialwrap-share-client` helper 隨 Linux 發行 bundle 放在 CLI 同目錄。詳見[分享一條 UART](docs/share.md)。

Windows 可用 `serialwrap share COM5 --profile prpl-template` 分享這一個 COM。隔離 daemon 只開所選的埠，先驗證公開入口，通過後才印出五分鐘內有效的一次性連線碼。沒有 `--profile` 時遠端只能觀看。本機 console 在整場分享中固定為同一個 `telnet://127.0.0.1:<port>`，Tera Term 可同時觀看。`serialwrap share status` 查看狀態；Ctrl+C 或 `serialwrap share stop` 會先撤銷授權再釋放 COM，加上 `--keep-log <檔案>` 或 `--discard-log` 決定 RX 紀錄去留。`serialwrap-share.exe` 隨 Windows 發行 bundle 提供；固定版本的 `cloudflared.exe` 另外下載，並核對 SHA-256。沒有安裝時，從 Release 頁面複製那一行 PowerShell（0.5.3 起）：全部下載物核對通過才執行，不需要管理員權限，結束後清掉自己的檔案。怎麼分享、連線、停止，以及受邀者能做什麼，都在一頁內：[分享一條 UART](docs/share.md)。Windows 原生與公網驗證仍待完成。

#### 發代號與入列（`tools/`）

管理端以 `tools/bench-issue.sh` 發代號，bench 端以 `tools/bench-enroll.sh` 入列。細節見[舊版 README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#發代號與入列tools)。

### Windows 與 WSL 共用 USB adapter（Rust 0.5.3，issue 322）

在 Windows daemon 的 `config.yaml` 設定 `windows.exclude_usb`，即可在 COM 換號後仍把指定 adapter 留給 WSL：

```yaml
windows:
  exclude_usb:
    - vid_pid: "10c4:ea60"
      serial: "ADAPTER_SERIAL"
    # 也可只依位置排除：
    - location: "Port_#0002.Hub_#0001"
```

每筆至少指定 `vid_pid`（`VVVV:PPPP`）、`serial`、`location` 之一；同筆全部符合，多筆任一符合，值不分大小寫。只填 VID:PID 會排除所有相符 adapter。格式錯的項目整筆不採用並記 WARNING，`doctor` 的 `usb_warnings` 逐筆列出。編輯後重新啟動 Windows daemon；未設定時沿用原有自動接管。只有新 COM 出現才讀 Enum USB／FTDIBUS，COM 消失即清除該筆快取。識別未知（權限不足、非 USB 或登錄 instance 衝突）仍自動接管，列在 `doctor` 的 `devices` 項之 `usb_unknown`；序號／位置未知時不匹配要求該欄位的條件。`location` 比對登錄 `LocationInformation`；CH340 的位置型 instance 不當序號，FTDI 序號由 USB 父節點核對，不猜通道後綴。

USB 識別反查先核對目前在場的 PnP instance；離線 adapter 留下的歷史 `PortName` 不會套給目前的 COM。核對失敗時身分維持未知，依 U4 保留自動接管。

`session list` 的選填 `usb` 物件（`vid_pid`、`instance`、`serial`、`location`），以及 `doctor` 裝置項的 `usb_devices` 可與 `usbipd list` 對照自動接管的 adapter；非 Windows 不輸出這些欄位。

同一個 COM 號換成另一塊板（在場的 USB 裝置清單改變）時，下一次掃描就會重新辨識並套用規則；只有修改 `exclude_usb` 設定才須重新啟動 Windows daemon。

1. 交給 WSL：在 Windows 仍持有時執行 `serialwrap device release --selector <Windows-session>`，新增該 adapter 的排除設定並重新啟動 Windows daemon，再執行 `usbipd attach --wsl --busid <BUSID>`。若 Windows 已排除且未建立 session，就不必 release。
2. 還給 Windows：執行 `usbipd detach --busid <BUSID>`，若仍有排除條件先移除並重新啟動 Windows daemon，再對保留的 RELEASED session 執行 `serialwrap device attach --selector <Windows-session>`；全新裝置則可自動接管。selector 用各 daemon 的 session 名稱，不一定等於 Windows 實體 COM 號。

原生 Windows 登錄行為、實體拔插與 usbipd 交接，尚未在實機驗證；目前只有假登錄測試與交叉編譯。

### 其他功能

- `serialwrap file push`／`file pull` 以附校驗的 base64 分塊經 UART 傳檔，見[檔案傳輸設計](docs/design-file-transfer.md)。
  - `file pull` 的時限（Rust 0.5.3 起，BC-46）：`--chunk-timeout`（預設 `max(profile timeout_s, 30)` 秒）是**多久沒有進展**就放棄，不是總時間。只有這次 pull 的 base64 內容行與開始、結束標記算進展，kernel log、prompt 重畫與其他輸出不算；停住的 pull 在最後一次進展後 N 秒回 `TRANSFER_TIMEOUT`，因此 115200 鮑率的 256 KiB、1 MiB 都能傳完。沒有指定 `--timeout` 時 CLI 等到 daemon 回覆（最多 630 秒：daemon 端 file.* 回覆上限 600 秒加 30 秒）；有指定時照你的值。接收階段另有總上限：自送出 pull 命令起 `max(N, 600)` 秒，即使一直有進展也到此為止，來源不會結束或週期性出現形如 base64 的輸出時也一定結束；需要更久的 pull（預設 N 下 115200 鮑率約 5 MiB 以上）回 `TRANSFER_TIMEOUT`、不寫本地檔，呼叫端此前已在 daemon 端 file.* 回覆上限 600 秒收到 internal timeout。Python 0.4.x 不變。
- `serialwrap event add --file rule.json` 在 RX 行符合 JSON 規則時執行有時限的 handler，見 [event trigger 設計](docs/design-event-trigger.md)。

- Rust 0.5.3（SC-43，issue 233）：`session_event` 規則在 `transport_stall` 與 `transport_recovered` 時通知；同次 STALL 經重探或 daemon 重啟仍只通知一次，收到 RX 後才重新武裝下一次 STALL。`serialwrap event test --selector COM0 --event transport_stall` 只預覽符合的規則 ID、不執行 handler；用 `event list` 查看已註冊規則。既有 RX 規則不變。0.5.2 新增規則時拒絕此種類，載入時跳過該檔並記錄規則錯誤；降版時請將新規則檔另存。
- Linux 可明確執行 `serialwrap device usb-reset --selector COM0`。CLI 讀取當下 session，解析 by-id → tty → USB busid、檢查使用狀態，並在同一次程序內於寫入前重核身分，再將 `authorized` 寫 0／1。daemon 只通知，沒有 USB 重置 RPC。READY／FLASHING、前景／背景命令、lease、有人開啟的主控 human console、同 USB 的其他序列埠（含未綁定埠）或外部 tty 持有者均須 `--force`；拒絕時列出受影響埠與 session。force 不能略過身分核對。重置只接受本機 Unix socket，核心對端 PID、PID／mount／user namespace 及 root／dev／sys 掛載必須與 CLI 主機一致；TCP 與轉送的 bench 端點即使是 loopback 也拒絕，請在 daemon 主機執行。session 回報的 attached tty 在首次檢查與寫入前均須符合 by-id 的裝置身分；holder 以 inode／裝置號判定，使用另一名稱開啟同一 tty 仍會擋下。權限不足回 `USB_RESET_PERMISSION_DENIED` 及完整的 `sudo /絕對路徑/serialwrap --socket <目前 endpoint> device usb-reset --selector COM0`（原命令有 `--force` 才帶），零寫入、不自行提權；sudo 重跑全部檢查。非 Linux、非 USB、by-id 不在或 sysfs 不可讀均失敗、不猜測。CLI 最多等 15 秒讓同一 by-id 重新列舉，再回報 `reenumerated`、`session_state`、`last_error`；只有 `TRANSPORT_STALL` 清除才說恢復。否則非零結束、回報「已重置，session 尚未恢復」並附下一步，不主動 attach。每筆通知在 actor 首次排入時固定啟停決定，包含排在保存失敗 STALL 後方的恢復事件；保存重試沿用該決定，actor 回條走立即回饋佇列。實體 USB 重置與真實重新列舉尚未在實機驗證；最後核對到寫入間毫秒級換板列為已知限制。見 [SC-43 規格](docs/serialwrap-spec.md#87-stall-通知與明確-usb-重置sc-43issue-233)。


### 停止診斷（issue 228）

RX STALL（`TRANSPORT_STALL`）是 TX 後沒有 RX 的疑似異常，不代表已證明核心故障。停止卡在 D state 是另一件事：WSL2 USB/IP 異常可能讓行程在 tty close 的 `usb_kill_urb` 等待，即使 SIGKILL 也無法退出，userspace 無法根治。0.5.x daemon 在既有五秒預算內明確關閉 UART，列出未收斂 session 並以 1 結束；這仍不能保證核心讓行程消失。

監管停止失敗後，`service stop` 與轉送至它的 `daemon stop` 附選填 `stop_diagnostics`，列出行程狀態、等待位置及 SIGKILL 證據。`doctor` 將 D 且有 pending SIGKILL 的殘留行程與一般多開分開說明。缺資訊標未知；殭屍或讀取途中消失標已停止。不增加訊號或等待；on-demand `daemon stop` 仍只回 RPC 確認、不等待退出。pending SIGKILL 可證明已送過，沒有 pending 不能證明從未送過。systemd 診斷依 proc cgroup 辨識實際 unit 與 manager 範圍，適用無參數 ExecStart；顯式 `--socket` 不會選到別的 daemon。快照前後核對 PID 建立時間，重用視為原行程已停止，身分無法核對時標未知。

[復原步驟](docs/serialwrap-spec.md#停止診斷與復原issue-228) 分開處理 RX STALL 與停止卡住：從 Windows 執行 `usbipd detach`／`attach` 後確認重新列舉；使用 `wsl --shutdown` 前保存工作，它會關閉**所有 WSL 發行版**。真正 USB/IP 異常、實體復原及 Windows 原生行為尚未在實機驗證；本項以假 proc 內容驗證。

### 測試

只新增的 pytest-bdd 試點（issue 270）位於 `tests/bdd/`；以
`python3 -m pip install ".[test]"` 安裝相依，再執行
`python3 -m pytest -q tests/bdd/`。產生的 `.feature` 以能力 tag
（`posix_pty`、`process_rpc`、`posix_only`）沿用既有 `-m` 選取方式。
`python3 -m tools.bdd_pilot` 重新產生，`--check` 核對 YAML 同步。
共用步驟 `tools/bdd_steps.py` 以 bridge 模式沿用既有 func-test runner 與 harness；
寫法見[撰寫說明](docs/regression-plugin.md#pytest-bdd-試點issue-270)。
既有測試與 nodeid 在 1.0.0 之後才評估轉換。

- 參考測試命令為 `python3 -m pytest -q tests/`。
- 實機穩定性套件：`python3 -m realhw --tier p0,p1`，見[檢查清單](docs/func-test/realhw-stability-checklist.md)。

#### TestPilot 回歸測試（#155）

只有實機才重現得出來的已修 bug，固化為 TestPilot plugin `serialwrap_regression`（`regression/`）的 case。以 `testpilot run serialwrap_regression` 執行；安裝、破壞性 case 的 gate 與 case↔issue 對照見 [docs/regression-plugin.md](docs/regression-plugin.md)。每份報告都寫明受測 daemon 的實作、版本與程式碼指紋；testbed 設了 `candidate_bundle` 時，受測 daemon 不是那個安裝包就整場拒跑。會重開板子的案例必須由板端 `boot_id`（或 uptime）證明真的重開過才算通過；testbed 只有一塊板時，需要兩塊板的案例列為環境不支援。

## 文件索引

| 主題 | 文件 |
|---|---|
| 規格與 API 契約 | [docs/serialwrap-spec.md](docs/serialwrap-spec.md) |
| Agent 操作指南（`serialwrap skill`） | [SKILL.md](sw_core/assets/skill/SKILL.md)、[SKILL_WINDOWS.md](sw_core/assets/skill/SKILL_WINDOWS.md) |
| 架構 | [GitHub Pages](https://hamanpaul.github.io/serialwrap/architecture/architecture.html)、[docs/architecture/README.md](docs/architecture/README.md) |
| Self-test | [docs/self-test.md](docs/self-test.md) |
| 命令完成條件、明示 reboot | [docs/command-completion.md](docs/command-completion.md)、[docs/expect-reboot.md](docs/expect-reboot.md) |
| 檔案傳輸、event trigger、heartbeat | [docs/design-file-transfer.md](docs/design-file-transfer.md)、[docs/design-event-trigger.md](docs/design-event-trigger.md)（[實作計畫](docs/plan-event-trigger.md)）、[docs/design-heartbeat-keepalive.md](docs/design-heartbeat-keepalive.md) |
| Smart4 console lock | [docs/smart4-console-lock.md](docs/smart4-console-lock.md) |
| setup 與既有 TCP endpoint | [docs/setup-tcp-endpoint.md](docs/setup-tcp-endpoint.md) |
| Windows 安裝、更新與回滾 | [docs/rust-refactor/deploy/windows-install-update-rollback.md](docs/rust-refactor/deploy/windows-install-update-rollback.md) |
| Agent 權限模型 | [docs/rust-refactor/deploy/agent-permission-model.md](docs/rust-refactor/deploy/agent-permission-model.md) |
| 安裝說明與已知問題 | [docs/rust-refactor/stage2-release-install.md](docs/rust-refactor/stage2-release-install.md) |
| 登入失敗後的 console 恢復 | [docs/login-failure-console-recovery.md](docs/login-failure-console-recovery.md) |
| Rust 重構規格 | [docs/rust-refactor/serialwrap-rust-spec-final.md](docs/rust-refactor/serialwrap-rust-spec-final.md) |
| 契約治理 | [docs/contracts-governance.md](docs/contracts-governance.md) |
| 實機測試 | [docs/func-test/realhw-stability-checklist.md](docs/func-test/realhw-stability-checklist.md)、[docs/regression-plugin.md](docs/regression-plugin.md) |

**舊版完整 README：**[adeae683 的 README.md](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md) 是 0.5.1 時點的完整舊版，含所有細節：狀態機與時序圖、profile 範例、診斷、Windows、Remote Support 逐步說明、Rust 重構基線比較與實機驗證手法。僅供查閱，不再維護。

## 版本

目前版本見 [`VERSION`](./VERSION)，版本歷程見 [`CHANGELOG.md`](./CHANGELOG.md)。0.5.0 起 Linux 與 Windows 的 daemon 都是 Rust 的 `serialwrapd`。與 Python 0.4.1 基線的 24 小時長跑比較見[舊版 README](https://github.com/hamanpaul/serialwrap/blob/adeae683/README.md#rust-重構基線比較與效益050)。

GitHub Release 頁面內容由 `CHANGELOG.md` 對應版本的 dated 段落產生（RC 頁面取自 `changelog.d/`）；正式 tag 缺段落時不會發布。見[發布內容程序](docs/rust-refactor/procedures/release-notes.md)。

---

## CLI help（命令說明）

以下為各命令 `--help` 的原文，由 policy_check R-16 與實際輸出逐字比對。

`serialwrap --help`：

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
