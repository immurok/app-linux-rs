# Changelog

All notable changes to the immurok Linux companion (daemon, CLI/TUI and PAM
module) are documented here. Versions follow the workspace crate version.

## 0.9.7-beta — 2026-12-23

### Security

- Agent approval now requires a visible, scrollable GTK dialog containing
  the complete argument list. Update imk, daemon, session agent and dialog
  together. Headless agent approvals are disabled.
- A fingerprint approval can cover one sudo PAM request from the approved
  process tree within ten seconds. If Linux cannot verify the wrapper's
  identity and ancestry, sudo follows its normal authentication flow.

### Fixed

- PAM: pressing a key at the terminal fingerprint prompt cancels the wait
  immediately and lets the password prompt take over. Input during the wait
  is hidden and discarded so it cannot reach the shell (app-linux-rs#43).

## 0.9.6-beta — 2026-12-17

### Security

- Daemon: the session-start challenge no longer fails open. A device that
  answered `CHALLENGE` with something other than a valid HMAC (twice), or
  did not answer it at all, used to be marked verified on the assumption it
  ran pre-CHALLENGE firmware. Every shipped firmware supports the challenge,
  so that fallback only let a peer without the shared key skip it. The
  session now ends and the daemon reconnects and challenges again
  (app-linux-rs#38). A device that answers the challenge with "not paired"
  is reported as no longer paired, and the session stays up so it can be
  paired again. Per-request approvals are still a bare OK from the
  device; binding them to a nonce needs a firmware change.
- Daemon: `AUTH` and `AGENT_APPROVE` are refused while this computer has no
  pairing data. The device counts as "verified" then only so that pairing
  can run, and nothing has proven the peer.

### Fixed

- Screen unlock on COSMIC: its locker honours logind's `Unlock` but never
  sets `LockedHint`, so a touch on the lock screen did nothing. In a COSMIC
  session (logind's `Desktop`) a touch with no pending request is now sent
  as `Unlock` even though the daemon cannot see the lock; the polkit/login
  follow-up pre-auth is still armed only when `LockedHint` showed the screen
  locked. Other desktops are unchanged, so long-press lock keeps working
  there; on COSMIC a long press right after a touch is still taken as the
  tail of an unlock (app-linux-rs#17, by Kelvin Chung).
- Daemon: `IMMUROK_ADAPTER` in `/etc/immurok/daemon.env` picks the Bluetooth
  adapter (name or MAC) on machines with more than one; unset, the default
  adapter is used as before (app-linux-rs#12, by chaseungjoon).
- `sudo -i` on Debian/Ubuntu now takes a fingerprint. It uses its own PAM
  service (`/etc/pam.d/sudo-i`); turning sudo on or off now updates that
  file too when the distribution ships it (app-linux-rs#35).
- Pairing as root (`sudo immurok-cli pair`) recorded root as the device
  owner, after which the real user's sudo was always refused with
  `NOT_OWNER`. Pairing as root is now refused with an explanation, and an
  owner of root left by an older version is replaced on the next pairing by
  a normal user (app-linux-rs#39).
- The session agent of an account with no active session (a lingering-only
  service account) reconnected once a second forever, and the daemon logged
  a warning for each attempt. The agent now backs off up to 5 minutes while
  it is refused, and the daemon logs the same refusal at most once every 10
  minutes, naming the request (app-linux-rs#25).
- The auth dialog crashed on X11 sessions where the session agent started
  before the display was up (it never had `DISPLAY`). The agent now takes
  the display variables from the user manager each time it opens a dialog
  or notification, and the dialog exits quietly when there is still no
  display instead of being read as a cancel (app-linux-rs#11).
- The auth dialog showed a missing-image icon on Adwaita, which names the
  icon `auth-fingerprint-symbolic`. It now uses the first fingerprint icon
  the theme has (app-linux-rs#14).
- `immurok-cli daemon restart` ran `systemctl --user`, but the daemon has
  been a system service since 0.6.0. It now restarts the system unit
  (polkit asks for authorization). The setup wizard and the TUI suggested
  `systemctl start` / `systemctl --user start`; both now say
  `sudo systemctl enable --now immurok-daemon` (app-linux-rs#18, #41).
- `imk` help said an agent approval arms a 5-minute sudo window; it is 10
  seconds (app-linux-rs#41).
- Debian/Ubuntu package: depends on `dbus-system-bus | dbus`, so it installs
  on Ubuntu 26.10, which ships dbus-broker (app-linux-rs#34).
- openSUSE Tumbleweed: the rpm could not be installed there because some
  dependencies go by other names than on Fedora. The same rpm now resolves on
  both, and the release build installs and removes it on Tumbleweed.
- The polkit policy's vendor URL pointed at an old repository.

## 0.9.5-beta — 2026-12-13

### Added

- Firmware update from a local file. The Firmware group on the GUI's Device
  page has a **From File…** button: pick a `.imfw` package, check the
  device version, target version (read from the file name) and size, then
  confirm. `immurok-cli fw flash <file.imfw>` does the same from a terminal
  (`-y` skips the prompt). Both wait for the device to restart and report
  the version it comes back with; the device itself still checks the
  signature and refuses downgrades. `immurok-cli ota` is unchanged and stays
  as the low-level push for development.
- GUI: the Fingerprints page's **Test** button now opens a Fingerprint Test
  window like the one in the macOS app (firmware 1.9.5 or later). Touch the
  sensor a few times and it shows the success rate, the average score and
  match time, the score range per finger, why touches failed, and a log of
  every touch. It ends with a plain conclusion: clean the sensor, or
  re-enroll the finger. **Copy Report** puts a text summary on the clipboard
  for support; it carries slot numbers, not the names you gave your fingers.
  While the window is open touches unlock nothing and a long press does not
  lock the screen. Older firmware keeps the single-touch test.
- Daemon: `SUBSCRIBE:FP_DIAG` socket stream. It holds the device in
  diagnostic mode (`CMD 0x14`) while a viewer is connected and relays each
  touch report (`0x24`). The mode ends when the viewer disconnects, and the
  device drops it on its own after 60 s if the daemon goes away.

### Changed

- GUI Keys page: the API row's **Show** button is now **Copy**. After the
  touch the value goes to the clipboard instead of a toast, and is cleared
  after 30 s if the clipboard still holds it. The value is never displayed.
- GUI Keys page: OTP, API and SSH are collapsible rows, collapsed by
  default; the add button stays on each header. A fetched OTP code shows a
  countdown ring for its 30 s period (red for the last 5 s) next to a Copy
  button, the row's other buttons hide meanwhile, and the row goes back to
  normal when the period ends. SSH rows show the key's SHA256 fingerprint
  (as `ssh-keygen -l` prints it) instead of the key type. Toasts on this
  page hide after 2 s.
- Enrollment guidance: the left / right steps now say "Shift slightly left
  2–5 mm" / "Shift slightly right 2–5 mm" instead of tilting 5–10°, in the
  GUI, TUI and CLI. The GUI's enrollment dialog draws the same illustration
  as the macOS app instead of a text arrow: a fixed sensor ring (narrower
  than the finger, so the centred first step reads clearly) over a
  rounded finger shape that slides to each step's position, with a pulsing
  arrow for the direction. The finger flashes orange when it moves or when
  a touch is rejected. The dialog's subtitle states the real touch count (6
  or 9) instead of always "six".
- Firmware updates are checked only when you ask. The GUI no longer checks
  the update server each time the Device page opens, and the TUI no longer
  checks at startup or when the Firmware tab opens. Use **Check for
  Updates** (GUI), `r` on the Firmware tab (TUI) or `immurok-cli fw check`.
  Opening the page still reads the device's version, so the old-signing-era
  warning still shows without a network check.
- `immurok-cli fw check` always asks the update server; it no longer reuses
  a result from the last 24 hours. `--force` is still accepted and does
  nothing.

### Security

- Logs: secrets are masked with a fixed `********` instead of being cut
  down to a length. Imports log as `KEY:IMPORT:********` (previously
  `<N chars redacted>`, which still gave away the secret's length), and an
  `imk run --agent` command logs as its variable names and program name with
  everything else masked, e.g. `TOKEN=******** curl ********`. This applies
  to the socket request log, the agent-context line of `AUTH` and the
  `AGENT_APPROVE` line. The session agent no longer writes a protocol line
  it does not recognise to the journal verbatim; only its first field is
  kept. The rules live in one place (`immurok_common::redact`).
- Daemon: the 0.9.4 fix took BLE frames out of the info log, but at info
  level (`RUST_LOG=immurok=info`) the daemon still logged every socket
  request verbatim. `KEY:IMPORT` / `KEY:OTP_IMPORT` / `KEY:API_IMPORT` carry
  the SSH private key, OTP seed or API secret in hex, so those secrets still
  reached the log — and, through `SUBSCRIBE:LOG`, any user with an active
  session. Import requests are now logged as the verb plus a length, and
  `imk run --agent` command lines (which often carry tokens in their
  arguments) as the program name plus a length. The default warn level was
  not affected.
- Removed the legacy per-user `immurok-daemon.service` from the repository
  root. Nothing installed it any more, but it still set `RUST_LOG=info`.

### Fixed

- Reading an API key value (GUI Copy, `imk get imk://api/...`) failed at
  once with `READ_FAILED:0x11` unless a fingerprint had been matched in the
  last 10 s. The firmware never prompts for API reads, it only reports that
  a touch is needed; the daemon now asks for the touch (as macOS does) and
  then reads the value.
- Daemon: adding, generating or deleting a key got slower the fuller the
  keystore was. After every such change the daemon re-read the whole
  category from the device before answering, so the n-th import paid for n
  entry reads. Around 30 SSH keys one import took over 10 s, past the
  firmware's keystore cooldown, so bulk imports (`key import-otp`, scripts)
  asked for a fingerprint again on almost every entry. The daemon now
  patches its key cache with the one entry it already knows (for a
  generated key it reads back just that entry) and stores the device's new
  count and checksum, like the macOS app. If the cache and the device do
  not line up it falls back to the full re-read.
- GUI enrollment: when verifying with an already-enrolled finger fails
  (no match after several touches, or the wait runs out), the error now
  shows on the verify page with an error icon. It used to jump to the
  capture page and show the error under an empty 0 % progress bar. The
  verify page is also no longer padded to the capture page's height, which
  left a large gap under the spinner.
- Enrollment with firmware 1.9.6. That firmware enrolls in 9 touches (centre,
  up, down, left, right and the four diagonals) and adds two retry states:
  contact area too small (7) and image too noisy (8). Released Linux builds
  treated both as a failed enrollment. They now shake the dialog and show a
  hint without moving the progress, and the step hints for touches 6–9 point
  diagonally (top-left, bottom-right, top-right, bottom-left) with matching
  arrows in the GUI, TUI and CLI. 6-touch firmware is unchanged. The CLI also
  prints a hint for "too much overlap" instead of the bare status code.
- Screen unlock on Cinnamon (Linux Mint): touching an enrolled finger on the
  lock screen did nothing. `cinnamon-screensaver` never sets logind's
  `LockedHint`, which is the only thing the daemon reads to know the screen
  is locked. The session agent now watches `org.cinnamon.ScreenSaver` and
  mirrors its state into the hint. Other desktops are unaffected: only
  Cinnamon's own bus name is watched, and GNOME and KDE keep setting the hint
  themselves.
- Packaging: on Fedora Atomic desktops (Silverblue, Kinoite, Bazzite and
  other rpm-ostree systems) a layered install left `immurok-daemon` and the
  per-user `immurok-session-agent` disabled, so nothing started after the
  reboot. rpm-ostree runs package scripts offline, where the `systemctl
  enable` calls were skipped. The package now ships systemd preset files and
  applies them on a fresh offline install. Installs on a running system
  (`dnf` / `apt` / `pacman`) are unchanged.

### Docs

- Install line for rpm-ostree systems, a troubleshooting entry for packages
  layered before this fix, and where to put Bitwarden's polkit action file
  when `/usr` is read-only.

## 0.9.4 — 2026-11-12

### Security

- Daemon: BLE frames were logged in hex at info level, the packaged default.
  That included every `KEY_WRITE` chunk — imported SSH private keys, OTP
  seeds and API secrets in plaintext — and every `KEY_READ` reply. The log
  file itself is root/`immurok` only, but `SUBSCRIBE:LOG` on the daemon
  socket hands the last 500 lines and the live stream to any user with an
  active logind session, so on a shared machine another logged-in user
  could read secrets as they were written. The daemon now logs warnings and
  errors only; frame dumps moved to debug level and need an explicit
  `--debug` (`IMMUROK_DAEMON_ARGS=--debug` in `/etc/immurok/daemon.env`),
  which also writes a warning line saying the log contains device traffic.
  `RUST_LOG=info` no longer shows frames either.

### Changed

- Daemon: `GET:INFO` reports the effective log level as `log=debug|info|warn`.
  The Settings app's Logs page shows it in the badge — "Live (warning /
  error only)" by default, "Live (debug)" with `--debug` — so a page that
  stays empty explains itself; `immurok-cli info` and the TUI print it too.
- Daemon: unit no longer sets `RUST_LOG=info`; it reads optional
  `/etc/immurok/daemon.env` for `IMMUROK_DAEMON_ARGS`. Unknown arguments
  make the daemon exit with status 2 instead of being ignored.

## 0.9.3 — 2026-11-10

### Fixed

- PAM: on Arch the generated `/etc/pam.d/polkit-1` had all four stacks
  `include password-auth` — a file Arch does not ship (it is called
  `system-auth`; `password-auth` is Fedora/RHEL). PAM can only report
  "unable to open config" for an include it cannot find, which takes down
  the account stack along with auth: the fingerprint was approved, yet
  `pam_acct_mgmt()` still failed, polkit read that as a failed
  authentication and re-prompted — an endless authentication loop. The
  include target is now picked by what the machine actually has
  (`password-auth` → `system-auth` → `common-auth`) and the helper refuses
  to write a config at all rather than fall back to a guessed name. A
  distribution's own `/usr/lib/pam.d/polkit-1` (Arch's polkit ships one,
  with the correct `include system-auth`) is now copied in preference to
  our template, so there is nothing left to guess. Affected 0.9.1 through
  0.9.3 on Arch and its derivatives; Fedora, Debian, Ubuntu and openSUSE
  were never affected.
- PAM: a config broken that way is now repaired instead of being left
  alone. It still carries the immurok auth line, so `pam install` reported
  `ALREADY_PRESENT` and `pam repair` answered "nothing to repair" on a
  machine whose polkit was looping. The helper now rebuilds a config it
  wrote whose `include` target exists in neither `/etc/pam.d` nor
  `/usr/lib/pam.d`, package upgrades run that repair for services already
  enabled, and `pam check` reports `BROKEN` with the missing target instead
  of `OK`. Configs you maintain yourself are never rebuilt, and a config
  that cannot be rebuilt is kept rather than deleted.
- ssh-agent: the fingerprint hint on the client's terminal ("Please verify
  your fingerprint...", the per-attempt "not recognized — N attempts left",
  and "Verified — signing...") was silently gone since the daemon moved to
  the dedicated `immurok` user. It drew the line itself, which needs two
  things that privsep took away: `readlink /proc/<ssh pid>/fd/2` (the ptrace
  check wants the same uid) and write access to the resulting `/dev/pts/N`
  (0600, owned by the logged-in user). Both failed best-effort, so every
  `git push` / `ssh host` waited on a fingerprint with nothing on screen —
  on every install, not just source builds. The daemon now pushes an enum
  hint code plus the client's pid to `immurok-session-agent`, which runs as
  the user and draws the spinner there. The sudo hint was never affected: it
  lives in `pam_immurok.so`, inside sudo's own process.
- daemon: a Bluetooth link the controller dropped without the kernel
  delivering a Disconnection Complete left BlueZ reporting `Connected` +
  `ServicesResolved` for a device that rejected every GATT operation with
  "Not connected" — a ghost link. The daemon believed those properties, so
  it re-ran a session every 30 s forever, never rebuilt the link, and every
  UI kept saying "Bluetooth connected, device starting up" with no device
  data behind it. A session that dies that way now forces BlueZ's state
  back to reality with one `Disconnect()`, which lets the next active
  connect make a real link; three ghost links in a row log that the
  controller itself looks wedged, with the recovery command.
- daemon: `link_up` is refreshed on every iteration of the wait-for-device
  loop. It used to be written only at the instant a session ended, so once
  the loop settled into its active-connect backoff (up to hours), the last
  value froze — `immurok-cli status` and the GUI sidebar reported
  "Bluetooth connected" for a link BlueZ already called gone.

## 0.9.2 — 2026-11-02

### Added

- gui: the window and header bar now read `immurok app v<version>`, taken
  from the crate version. It also makes a resident instance running a
  replaced binary obvious at a glance — the title bar shows the old version.

### Changed

- make install / verify-fresh.sh: all output and comments are English, in
  line with the rest of the Linux companion.

### Fixed

- daemon: unpairing now purges the key cache. `SLOT:CLEAR` / factory reset
  dropped the pairing material but left `ssh_keys.json`, `key_names.json`
  and `keystore_digests.json` in `/var/lib/immurok`, and no reader checks
  which device a cache came from — so after unlinking and linking a *new*
  device, the GUI Keys page, `imk LIST/GET ssh` and the SSH agent kept
  serving the old device's OTP and SSH entries. The surviving digest file
  made it worse: a fresh device's `KEY_COUNT` could read as a cache *hit*
  and skip the full re-read, pinning the stale entries in place.
- daemon: re-sync the key cache right after a successful pairing, instead of
  waiting for the next reconnect. The connect-time sync has already run by
  then (with no pairing to read keys with), so the cache would otherwise sit
  empty for the rest of the session.
- make install: the session agent is now `enable`d and `restart`ed instead of
  `enable --now`. `--now` is a no-op on an already-running unit, so
  `immurok-session-agent` kept running a binary that had been replaced —
  across any number of installs, with nothing reported. A new
  `scripts/verify-fresh.sh` runs as the last install step and fails the
  build if any of the three long-lived processes (daemon, session agent,
  resident GUI) is still older than the binary on disk, naming the command
  that replaces it. "New code on disk, old code running" presents as "my
  change had no effect" and is otherwise silent.
- make install/uninstall: refuse to run as root. Both targets are half
  user-level (`systemctl --user`, GUI autostart, `$HOME` cleanup) and only
  shell out to sudo for the root half; under `sudo make` the user half
  silently breaks — `systemctl --user` finds no session bus, `$HOME` becomes
  `/root` — and `target/` is left root-owned, which breaks the next
  unprivileged `cargo build`. The check is a parse-time `$(error)`, so it
  fires before anything builds. `make build` as root is still allowed.
- gui: the Keys page re-reads the daemon cache when it comes back into view
  and whenever the device's connection state changes. It used to read once,
  at window construction, and never again — so after relinking to a new
  device it kept listing the *old* device's OTP/API/SSH entries even once the
  daemon cache was already correct (the connect-time sync lands after the
  window is up). A key added or deleted from the CLI was invisible for the
  same reason.
- pam-helper: `add` can now install into a service whose config the
  distribution ships in `/usr/lib/pam.d` — it copies the vendor file into
  `/etc/pam.d` (which PAM prefers) and edits the copy. Distributions have
  been moving stock PAM configs there (Arch's gdm, for one), and pacman then
  leaves a locally edited `/etc` copy behind as `.pacsave`, so the line
  disappears on a system upgrade and `add` could only answer
  `ERROR:FILE_NOT_FOUND`. `remove` now deletes any file we created outright
  (vendor copy or polkit-1 template) so the distribution's own config takes
  effect again, instead of leaving a stale `/etc` override shadowing it.

### Removed

- gui/cli/tui: dropped the "Login screen (gdm)" PAM entry. The module
  returns `PAM_IGNORE` for `gdm-password` on purpose (`pam/fp_policy.h`) —
  the graphical screen has no controlling tty, so blocking there stalls
  password entry — and fingerprint unlock of a locked session runs
  out-of-band through the daemon's `loginctl unlock-session`. The row
  therefore offered an install that changed nothing while reading "Not
  installed", which looks exactly like broken unlock. `install-root.sh` now
  strips the line instead of adding it, and `remove gdm-password` stays
  available so uninstall still cleans up machines that got it from an older
  version. If greeter (login-screen) fingerprint is ever built, its hook is
  GDM's own `gdm-fingerprint` service, not `gdm-password`.
- daemon: `gdm-password` left `UNLOCK_FOLLOWUP_SERVICES` for the same
  reason — a pre-auth grant for a service the module never asks about could
  not be consulted.

## 0.9.1 — 2026-10-24

### Added

- gui: first-run setup wizard (Welcome → Install check → Bluetooth → Link →
  Fingerprint → Done) ported from the macOS flow (`docs/setup-wizard-flow.md`
  upstream): live completion checks, auto-advance, skippable fingerprint
  step, "Later" to dismiss. Opens on first launch, from the header menu, or
  with `immurok-gui --setup`; unlinking from the Device page brings it back
  on the next launch.
- gui: link guide dialog with a device illustration — bottom face with a
  halo on the button, top face with a finger for the second-host step —
  driven by `PAIR:PROGRESS`; shared by the wizard and the Device page.
  Timeout text explains the second-host finger step and the factory-reset
  escape for second-hand devices.
  When linking fails, the guide closes and an error dialog explains the
  failure together with the Bluetooth connection parameters read from the
  device right then (`GET:CONN_PARAMS`); a supervision timeout under 3000 ms
  is called out as the cause with the advice to disconnect and reconnect the
  device in Bluetooth settings so the parameters are renegotiated.
- gui: app icon — the macOS AppIcon artwork, installed into hicolor
  (16–512 px) by the package and `make install`, used by the desktop entry,
  window icon and the wizard sidebar.
- gui: clicking the firmware line in the sidebar device card reads the live
  Bluetooth connection parameters from the device (interval, peripheral
  latency, supervision timeout) and says whether the link is long enough for
  linking and SSH signing. New daemon request `GET:CONN_PARAMS`
  (device command `GET_CONN_PARAMS` 0x03, firmware 1.8+).
- gui: sidebar navigation; Features moved to its own page; bundled fingerprint icon
- gui: sidebar device card, consistent icons, Firmware folded into Device, actionable empty states, header-placed actions
- gui(keys): add SSH (generate/import), OTP (single + file import), API entries; capacity and empty states; inline OTP code with Copy
- client: OTP/SSH parsing shared via immurok-client (keys_import / ssh_import); CLI/TUI use it
- **Distribution packages.** `.deb` (Debian 12+ / Ubuntu 24.04+), `.rpm`
  (Fedora 43+) and Arch `.pkg.tar.zst`, amd64 and arm64, built by GitHub
  Actions on every `v*` tag and attached to the release together with
  `SHA256SUMS`. One package installs the daemon, CLI/TUI, `imk`, the GTK
  settings app, the session agent and the PAM module; the daemon is started,
  the session agent enabled for every user and the settings app registered
  to autostart. Pairing and enabling the PAM hooks stay manual by design.
  `make package` builds the same three packages locally (needs nfpm and the
  GTK 4 / libadwaita dev headers), `make verify-pkg DISTRO=…` installs one in
  a distro container.
- `make install` and a package install now refuse to coexist (each detects
  the other); unit files reference `/usr/bin` and are rewritten for
  `/usr/local` at install time.

### Changed

- gui: terminology split — the desktop's Bluetooth step is "connect", the
  app-level key exchange is "Link / Unlink" (was "Pair / Unpair / Unbind");
  the sidebar device card shows both layers on two lines. Wire commands and
  `immurok-cli pair` are unchanged.

### Fixed

- daemon: right after linking, the Two Hosts card said it could not tell
  which slot is this computer's until the device reconnected. `SLOT:STATUS`
  only claims a slot after a real challenge-response, which ran at session
  start only; the daemon now runs one challenge immediately after a
  successful ECDH link, so the card updates on the next poll.
- daemon: after "Unlink" (own-slot `SLOT:CLEAR`) the daemon got stuck in a
  dead BLE session that it reported as connected for good: `status` said
  Connected with no device name, firmware or battery, every request failed,
  and the device's new identity was never picked up. The firmware erases its
  bond, drops the link and reboots under a new address after clearing our
  slot; the daemon re-dialled the stale BlueZ bond, BlueZ showed it connected
  while rejecting every ATT request, the session started anyway, and the
  helper never saw a disconnect because the Connected=false transition
  happened before it subscribed and the device object was later removed
  without one. Four fixes: the helper reads `Connected` once at startup,
  watches `InterfacesRemoved` for its device and polls `Connected` every 5 s;
  a GATT write failing with "Not connected" / object-gone ends the session
  immediately; a device whose GATT services do not resolve within 5 s is no
  longer used for a session; and a confirmed own-slot clear removes the old
  BlueZ bond (`RemoveDevice`) so nothing keeps connecting to it.
- daemon: a Bluetooth connect took up to ~20 s to turn into a usable session.
  The notify helper subscribed to HID / battery characteristics before saying
  READY, each CCCD write queueing behind BlueZ's own HID setup on the fresh
  link; the daemon gave up after 5 s and respawned, and the orphaned helper
  kept competing for the link (19 s and three attempts seen in the log). READY
  now follows the RSP subscription alone, the extra subscriptions run in the
  background with timeouts, the ready timeout is 20 s and a late helper is
  killed before the retry.
- daemon/gui: a `[0x30][0xFF]` / `[0x31][0xFF]` reply during linking (the
  device aborted the ECDH step — supervision timeout too short, or key
  generation failed) was reported as `PAIR_INIT bad response: 30ff`. It now
  says what happened, includes the last connection parameters the device
  reported, and the link guide tells the user to reconnect the device and link
  again (on Linux the kernel queues accepted connection-parameter updates on
  its cmd_sync worker; in the observed failure the update never landed on
  that connection, while a fresh connection linked at once). The daemon
  also re-arms its pairing deadline for 30 s once the button is pressed, so
  a slow parameter grant plus the ECC step never runs out the button window.
- gui: the setup wizard is transient for the settings window, so clicking the
  settings window no longer hides the wizard behind it; a wizard opened first
  (`immurok-gui --setup`) is re-parented when the settings window appears.
- status: `STATUS` gained a seventh field, `link_up` — BlueZ link connected but
  session not ready. The wizard's Bluetooth step, the GUI sidebar, `immurok-cli
  status` and the TUI header say "starting up" for those seconds instead of
  "not connected".
- gui: a resident instance (`--gapplication-service`) started before `make install`
  kept serving every later launch with the old binary — the setup wizard did not
  come back after Unlink, fixes looked unapplied. `make install` / `make uninstall`
  and the package post-install now stop it (`scripts/retire-gui.sh`, new `retire`
  action), and `immurok-gui` itself asks a resident instance running a replaced
  binary to exit before forwarding to it.
- **`imk run --agent` commands longer than ~500 bytes were reported as
  "rejected by user".** The daemon read a request into a 512-byte buffer;
  the tail stayed in the socket, where the approval handler's disconnect
  probe read it and cancelled the request before the dialog could wait for
  a touch. The buffer is now the protocol maximum (`MAX_REQUEST_BYTES`,
  64 KiB); a request that fills it answers `ERROR:TOO_LONG`, bytes after
  the request line answer `ERROR:PROTOCOL`, and the disconnect-probe path
  returns `ERROR:PROTOCOL` instead of `DENY:REJECTED`.
- **Multi-line agent commands showed only their first line in the approval
  dialog.** The socket protocol is line-based and `imk` sent the command
  raw, so the user approved `sudo bash -c ` with the body hidden. `imk` now
  escapes `\n`, `\r` and NUL to their visible two-character forms before
  sending, and refuses oversized commands up front with a hint to wrap a
  script file instead.

## 0.9.0 — 2026-09-18

### Added

- **PAM, Firmware and Logs pages in `immurok-gui`**, matching the TUI:
  per-service install state with pkexec-backed Install / Remove / Repair and
  the daemon isolation banner; update-server check, direct / two-hop /
  resumed plans and OTA progress (window locked while updating); live daemon
  log tail with level colouring and pause-on-scroll. The Device page shows a
  firmware-update hint after a silent 24 h-throttled check.
- `immurok-client`: `fwupdate` (moved from the CLI) and `pam` modules shared
  by CLI, TUI and GUI.

## 0.8.0 — 2026-09-18

### Added

- **Fingerprints page in `immurok-gui`.** Enroll with the six-step guided
  capture (the device's "too similar, shift your finger" reject is shown as
  a nudge instead of a failure), delete, rename (local names in
  `gui.json`), Test Fingerprint, and the host-switch finger (slot 5).
- **Two Hosts group on the Device page.** Both host slots with a "This
  computer" mark, Pair / Unpair, pairing progress text, and unbinding the
  other computer after one fingerprint touch.
- `immurok-client`: `fingerprint`, `enroll_session` (testable enrollment
  state machine), `hosts` and `enroll_hint` (moved from the CLI) modules.
- `immurok-common`: `EnrollEvent::Overlap` (0x06) and
  `PairProgress::from_wire`.

### Changed

- The GUI's error texts for fingerprint-gate outcomes now match the
  daemon's actual messages (timeout / cancelled / no match).

## 0.7.0 — 2026-09-18

### Added

- **`immurok-gui` — a GTK4 / libadwaita settings app.** Same daemon socket as
  the TUI, same one-request-per-connection protocol. Phase 1 ships the Device
  page (status, feature toggles, pair / unpair) and the Keys page (OTP / API
  reads through the device's fingerprint gate, SSH public key copy, delete).
- **Quick-fill panel.** `immurok-gui --quick-fill` (bind it to a key in your
  desktop's shortcut settings) pops a search list of your keys; pick one,
  touch the device, and the value lands in the clipboard with a notification
  and is cleared 30 s later. Typing straight into the focused field and
  portal-registered hotkeys follow in 0.8.
- `immurok-client` crate: the socket client shared by CLI, TUI and GUI.

### Changed

- `make` skips `immurok-gui` when GTK4 / libadwaita development headers are
  missing, so daemon-only installs need no new dependencies.

## 0.6.0 — 2026-09-05

### Added

- **Privilege separation — the daemon no longer runs as you.** It now runs as a
  dedicated system user (`immurok`) from a sandboxed systemd *system* unit, so a
  compromised user process can no longer read the pairing key, replace the
  binary, or squat on the socket path.
  - Every `$HOME`-derived path is gone. Runtime / state / log directories
    resolve as `IMMUROK_*` override → systemd `RUNTIME_DIRECTORY` /
    `STATE_DIRECTORY` / `LOGS_DIRECTORY` → compile-time default, shared by the
    daemon and the CLI (set `IMMUROK_*` to run the whole stack out of a scratch
    directory during development). `pairing.json`, settings and the key cache
    live in the state directory (`0700`); the log is `0640`.
  - The PAM channel moved from `/run/user/<uid>/…` to a fixed
    `/run/immurok/pam.sock`. The module `lstat`s the directory before
    connecting and requires it to be owned by root *or* the daemon user and not
    group/world-writable — `RuntimeDirectory=` chowns it to the service user, so
    demanding root ownership would lock us out 100% of the time.
  - Packaging: system unit, `tmpfiles.d`, a BlueZ D-Bus policy and a polkit rule
    for logind screen lock (`lock-sessions` — logind has no separate
    `unlock-sessions` action).
- **`immurok-session-agent` — a user-level agent for everything that must happen
  inside your session.** The system daemon has no display, no session bus and
  (with `ProtectHome=yes`) no home directory, so authorization dialogs, desktop
  notifications and `~/.ssh/config` management are now driven over a long-lived
  connection with a five-line text protocol (`UI:DIALOG:AUTH`,
  `UI:DIALOG:AGENT:<secs>:<cmd>`, `UI:DISMISS`, `NOTIFY:<text>`,
  `SSH_TAKEOVER:ON|OFF`, plus `UI:CANCEL` back). It holds no keys and takes no
  part in authorization: killing or spoofing it buys you a missing dialog or one
  spurious cancel, never an approval — the gate is the touch on the device. It
  binds to `default.target`, not `graphical-session.target`, so tty logins still
  reconcile SSH takeover.
- **Per-command authorization tiers**, replacing the old "peer uid == our uid"
  check that locked out the device's owner once the daemon changed identity.
  `AUTH` is accepted only from root/polkitd; read-only commands from any local
  user; everything else requires an active local session (via logind, falling
  back to a recorded owner uid when logind is unavailable). Rejections return
  `DENY:NOT_AUTHORIZED` instead of dropping the connection. The owner uid is
  persisted and checked against the `AUTH` user field — the socket is now
  machine-wide, so without that a second account's `sudo` could be approved by
  the owner's touch.
- **CLI/TUI read their data over the socket** now that the daemon's files are no
  longer readable by you: `KEY:CACHE:<ssh|names>` returns the on-disk cache
  verbatim (deliberately answered before the connectivity check — a cache that
  needs the device present is not a cache), and `SUBSCRIBE:LOG` streams a
  500-line ring buffer followed by live output, replacing the TUI's `tail -F`
  subprocess. `GET:INFO` gained `uid=` and `sock=`; `immurok-cli settings` and
  the TUI PAM tab show whether the daemon is actually isolated — in red and
  pinned to the top when it is not.
- **Acceptance scripts.**
  - `scripts/test-install.sh` — fetch, dependency pre-flight, build, install,
    per-assertion PASS/FAIL/SKIP. It refuses to run as root (half the assertions
    are "an unprivileged user cannot do this", and root passes them all), tells
    the four device states apart (`disconnected` / `unpaired` / `unverified` /
    `ready`) instead of emitting nonsense failures on an unpaired machine, and
    never reports "all passed" when something was skipped.
  - `scripts/test-isolation.sh` — six assertions, each of which *must* fail:
    delete the socket, squat in the runtime directory, kill the daemon, read
    `pairing.json`, modify the binary, and send `AUTH` straight down the socket.
  - `scripts/diag-device.sh` — dumps the device's raw reply frames instead of
    local inference, for the case where every local view says "Connected /
    Paired: Yes" while authentication silently fails.
- **Agent context for log attribution is registered in memory** by the daemon
  on `AGENT_APPROVE`, keyed by the `SO_PEERCRED` pid, replacing the `0600`
  marker files the daemon could no longer read. It is still only used to label
  log lines, never to grant anything — and it no longer requires a
  world-writable directory under `/run` or risks leaking the command text of
  `imk run --agent` to other local users.

### Fixed

- **A factory-reset device no longer fails silently everywhere while every
  screen says things are fine.** With the host's `pairing.json` still in place,
  the firmware's pre-pair whitelist rejects every authentication command with
  `0xF2` (`NOT_PAIRED`), so `sudo`/`pkexec`/`imk` fall back to a password while
  the UI keeps reporting `Paired: Yes`. The device said so twice and the host
  heard neither: the `paired` byte parsed out of `GET_STATUS` was read by
  nobody, and the `0xF2` replies were swallowed by the challenge's "unknown
  response → assume verified" compatibility branch.
  - The self-reported `paired` bit is now honoured: no challenge, no
    `is_device_verified` (which already gates key sync), and a desktop
    notification. **The session stays up** — re-pairing itself needs a live BLE
    session, and tearing it down here would leave the user permanently stuck.
  - `STATUS` gained a `device_unpaired` field (appended, so positional clients
    are unaffected); the CLI prints `No (device says so)` with the command to
    run, and the TUI shows a banner. The flag is cleared as soon as pairing
    succeeds, so the warning does not linger into the next reconnect.
- **`pair` no longer bounces you back with "Already paired. Unpair first"** when
  the device denies the pairing — in that state the local record is waste paper,
  and `status` was already telling you to run `pair`.
- **The challenge retries once before falling back to old-firmware
  compatibility.** Genuinely old firmware fails consistently; a misrouted
  response is a one-off. Both raw frames are logged.
- **The daemon waits for the BLE helper to be ready before sending commands.**
  It used to start writing ~49 ms before the helper attached to D-Bus: the first
  `GET_STATUS` write failed immediately and was skipped by an `if let Ok(rsp)`,
  the challenge failed the same way and landed in the "assuming verified" arm —
  a session that had never exchanged a single byte reported
  `is_device_verified=true`. The session now awaits `READY` (5 s cap) and ends
  itself for a reconnect otherwise, and a failed challenge ends the session
  instead of claiming verification.
- **`pkexec`'s `exec.path` no longer points into a user-writable directory.**
  The PAM helper was installed to `~/.local/bin`, where any process of that user
  could rewrite it and wait for one admin authorization to get root. Binaries
  now install to `/usr/local/bin`.
- **A socket bind failure exits with status 1.** Previously any `select!` branch
  returning ended `main()` with exit 0, so `Restart=on-failure` never fired and
  fingerprint auth died silently (falling back to passwords, with no explanation
  anywhere).
- **Screen-lock detection rewritten on logind's `LockedHint`** — the system
  daemon has no session bus, so the old path logged an `EACCES` every 5 seconds
  and touch-to-unlock silently did nothing. Lock/unlock now name the owner's
  graphical session explicitly; the argument-less form acts on the caller's own
  session, which a system daemon does not have.
- **The authorization dialog's exit is no longer read as "user cancelled".**
  Under the system daemon the GTK process necessarily exits at once (no
  display), which rejected every `imk run --agent`. With no
  `DISPLAY`/`WAYLAND_DISPLAY` no dialog is spawned and the touch-only gate is
  used.
- **The SSH agent socket no longer locks out its owner** — `0600` plus a
  same-uid check was unreachable once the daemon changed users. It is `0666`
  with the same session check as the management commands; the containing
  directory is not writable by ordinary users, so the permission bits do not
  widen the boundary.
- **The unit no longer sets `SupplementaryGroups=bluetooth`** — the group does
  not exist on Arch and systemd treats a missing group as a hard failure, so the
  unit would not start at all. The installer runs `usermod` when the group is
  present.
- **`immurok-cli settings` works before pairing.** It now also reports whether
  the daemon is isolated and how PAM is wired — purely local facts, and a fresh
  unpaired install is exactly when you want to see them. Writes are still gated.
- **PAM `connect()` is non-blocking with a 2 s cap.** `SO_SNDTIMEO` does not
  cover `connect()`, and `AF_UNIX` blocks indefinitely when the peer exists with
  a full accept queue — this was the only unbounded wait on the PAM path, and it
  sat before the Ctrl+C escape loop.

### Changed

- Workspace crates bumped to **0.6.0**.
- **`make install` installs a system unit and a dedicated user** instead of a
  user unit in `~/.local/bin`. All root steps are collected into
  `scripts/install-root.sh` and invoked with a single `sudo` — with no tty,
  sudo's timestamp is keyed by ppid and every make recipe is a new parent, so
  scattered `sudo` calls would drop into a password prompt halfway through an
  install that has just broken fingerprint `sudo`. The helper gained
  `migrate-daemon` / `purge-daemon`, which create the user, move the data, stop
  the old user-level daemon, start the system one and remove the stale polkit
  overrides in one step, leaving no window with two daemons fighting over BLE.
  `purge-daemon` keeps your data unless asked otherwise.
- **The polkit sandbox overrides are deleted rather than amended.** What blocked
  us was `ProtectHome=yes` (it masks all of `/run/user/<uid>`), not
  `ProtectSystem=strict`: connecting to a socket under a read-only `/run`
  succeeds, since the kernel's `EROFS` check applies to REG/DIR/LNK only. The
  previously specified `ReadWritePaths=/run/immurok` would actively break the
  machine — `RuntimeDirectory=` is removed when the service stops, and pointing
  a unit at a missing path fails it with 226/NAMESPACE, which would take polkit
  itself down.
- Verified end to end on **Arch**, **Fedora 44 with SELinux Enforcing**
  (no `.te` policy module needed — `policykit_auth_t` reaches the socket under
  `/run/immurok`) and **Ubuntu 24.04** (older polkit's setuid helper path, PAM
  modules in `/lib/x86_64-linux-gnu/security`, `common-auth` in the polkit-1
  template).

## 0.5.0 — 2026-08-05

### Added

- **Two-host support — pair one device with two computers.** A device can now be
  registered to a second host and switched between them by fingerprint. Daemon,
  CLI and TUI gained full dual-host awareness:
  - **Register a second host** with a registered fingerprint **plus** the device
    button — two physical-presence gates, no shared secret to type. The CLI/TUI
    shows a `(1/2) (2/2)` two-step prompt driven by the device's `PAIR:PROGRESS`
    events, which distinguish first-host pairing from second-host enrollment.
  - **Switch fingerprint (slot 5)** — enroll / delete / list it like any finger.
    It hands the device to the other host, which advertises a **distinct BLE
    identity per slot**, so macOS/Linux see each side as a separate peripheral.
  - **Cross-slot unpair** — clear the *other* host's slot from either machine.
    The device recycles that slot's SNV bond and rotates its BLE address
    (generation bump) so the removed host won't auto-reconnect; where the peer
    address is unknown it degrades gracefully. A follow-up prompt walks you
    through forgetting the stale device in your Bluetooth settings.

- **`slot` CLI commands** — `slot status`, per-slot `unpair`, and a separate
  whole-device `factory-reset`. Unpair no longer implies a factory reset: it
  clears the current slot, and full-device erase is its own command.

- **TUI Hosts panel (`H` menu).** Lists both host slots, marks *this computer*
  prominently, shows bound/empty state, and drives unpair by explicit slot
  selection. The fingerprint block now shows all 6 slots (5 fingers + switch).
  During enrollment you can choose an auth finger or the switch finger.

- **Socket protocol: `SLOT:*` and `FACTORY_RESET`.** New commands expose slot
  status / clear and whole-device reset; `PAIR:RESET` is redirected to clear the
  current slot. `DaemonClient` gained per-call read timeouts.

### Fixed

- **`unpair` no longer deadlocks when the device is parked on an unpaired
  slot.** An unsatisfiable pre-check trapped the flow; recovery paths
  (factory-reset / current-slot clear) were opened up for that state, and the
  single-host `unpair` pre-check no longer walks into an irreversible trap.
- **`unpair` wording corrected** in three places — going offline isn't a one-way
  door, the slot really is cleared, and old firmware still needs a
  factory-reset.
- **`0x34` / `0x03` device notifications no longer land in the command-reply
  channel** — they were occasionally decoded as generic command responses. Added
  a dedicated `classify_unpair_response` pure decoder.
- **Pairing progress hardened** — an atomic claim filters button notifications
  arriving outside the pairing window; the second-host button window gets an
  extra round.
- **Slot status no longer labels an empty active slot as "this computer."**
- **No startup black screen**, and the Hosts panel is no longer wiped by a
  transient BLE failure.
- TUI brought in line with the CLI: `u` requires confirmation, pairing matches
  exactly, and unpair is no longer blocked by a local gate.

### Changed

- Workspace crates bumped to **0.5.0**.
- TUI Hosts rows restyled to `▶ [✓] Host N: paired`; the device-location marker
  appears only when abnormal and stays within 44 columns.

## 0.4.0 — 2026-07-31

### Added

- **SSH takeover toggle.** The daemon can now route *all* SSH through the
  device-backed, fingerprint-gated SSH agent by managing a sentinel-delimited
  block in `~/.ssh/config`:

  ```
  # >>> immurok managed — do not edit (toggle in immurok app) >>>
  Host *
      IdentityAgent /run/user/<uid>/immurok/agent.sock
  # <<< immurok managed <<<
  ```

  Everything outside the block is preserved; the file is rewritten atomically
  with `0600` permissions, and an unterminated block is left untouched rather
  than being repaired destructively. The setting is persisted, applied at
  startup and reconciled against the on-disk config, so the file and the
  daemon state cannot drift apart.

  Toggle it with `h` in the TUI Unlock panel, or over the socket protocol with
  `SET:SSH_TAKEOVER:1` / `:0`. On-disk SSH keys stay in place as a fallback —
  turning the toggle off reverts SSH to your system keys/agent.

### Fixed

- **Ctrl+C now cancels the fingerprint wait for `sudo`, `ssh` and `git`.**
  Previously the wait ignored Ctrl+C and the device LED kept blinking until the
  request timed out (up to 40 s for PAM, 50 s for the SSH agent).
  - *PAM side:* `sudo` masks `SIGINT` for the duration of `pam_authenticate`, so
    the signal never reached the module. It is now received through a
    `signalfd` folded into the existing `select()` loop — deliberately not a
    `sigaction` handler, since a handler installed from a `dlopen`'d module
    becomes a dangling pointer once libpam `dlclose()`s it in `pam_end`.
    `signalfd` delivers `SIGINT` even while it is masked. On Ctrl+C the module
    cancels the wait and falls through to the password prompt (`pam_unix`).
  - *SSH agent side:* the signing loop only awaited the fingerprint gate and its
    deadline, so a client killed with Ctrl+C left the gate (and the device LED)
    open. The client socket is now watched for disconnect and the gate is
    cancelled directly.

- **Device fingerprint gate is released immediately on cancel.** The cancel path
  used to enqueue `GATE_CANCEL` through the BLE send queue, but the single BLE
  worker was parked inside the auth request waiting for the touch — so the
  queued command sat behind it and never reached the device (and blocked the
  cancelling task for the whole timeout). Cancellation now wakes the parked wait
  through the `auth_dialog_cancel` notify, which writes `GATE_CANCEL` straight to
  the device; the LED stops right away.

- **GNOME screen unlock no longer stalls a typed password.** On the
  `gdm-password` PAM stack, `pam_immurok` ran as `auth sufficient` and blocked in
  its wait loop; its keypress-cancel fallback reads `/dev/tty`, which the
  graphical unlock has no controlling terminal for, so the loop could not be
  cancelled and a typed password was stalled until the 40 s timeout or three
  denied scans. `pam_sm_authenticate` now returns `PAM_IGNORE` for
  `gdm-password` before doing any socket work, letting the stack fall through to
  `pam_unix`.

  Fingerprint unlock for this service is unaffected — it is handled out of band
  by the daemon via `loginctl unlock-session` on a proactive match. `sudo` and
  `polkit-1` still block on touch-to-auth; the decision is keyed on the service
  name rather than tty presence, so tty-less `polkit-1` does not regress. A side
  effect is that the daemon no longer spawns a GTK dialog for `gdm-password`,
  which also removes an input-grab conflict on the lock screen. Covered by a new
  C unit test (`make test` in `pam/`).

- **PAM module is installed via atomic rename.** `install`/`cp` overwrote
  `pam_immurok.so` in place while the running `sudo` still had that exact file
  mapped; mutating its bytes underneath corrupted the module's code pages and
  crashed it in `dlclose` at `pam_end` (SIGSEGV into a scrambled fini address).
  The build now writes a temp file and `mv -f`s it into place (same-directory
  atomic rename), so the inode a running process mapped stays intact and later
  authentications pick up the new one.

- **Long commands are fully readable in the agent authorization dialog.** The
  command is rendered as a word-wrapped pill of up to 5 lines (ellipsized past
  that) instead of a single truncated line; the window widened from 420 to
  560 px and the hard truncation limit went from 80 to 300 characters. The plain
  PAM fingerprint dialog layout is unchanged.

### Changed

- The TUI SSH takeover toggle applies immediately on `h` — consistent with the
  sudo/polkit/screen switches — instead of opening a y/n confirm dialog. The
  consequence is shown as a non-blocking note on the result line. Dropping the
  dialog also removed the refresh race the confirm flow had to guard against
  (no dialog can now stay open across the 2 s refresh).
