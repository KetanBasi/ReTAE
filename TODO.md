# TODO — blocked on hardware or another machine, or queued

Update in place: delete an item when done and put the result where noted (interop results go to
`docs/interop.md`, S5). `§12` means the PLAN.md checklist. `Nx`/`Dx`/`Ex` refer to `NOTES.md`.

## Needs real hardware or another machine
PLAN §12 status: **all six items are still unproven**. 1–3 are under Android, 4 under Wi-Fi, 5 under VoiceMeeter interop, 6 under Windows.
- [ ] **VoiceMeeter interop (§12.5)**, the rest (its Int16 audio and its ping answer work, `docs/interop.md` §1):
  - our Int16/Int24/Float32 at 128 and 256 frames play there; its Int24/Float32 and other packet sizes decode here;
  - how VoiceMeeter lists us (it answers our ping);
  - it accepts our VBAN-TEXT (`0x40`, stream `Command1`); we answer its ping and identify correctly;
  - audio from VoiceMeeter out of a real output device on Linux, listened to.
- [ ] **Windows, one combined session (S6, all of it compile-checked only)**; the step-by-step list is `docs/windows-testing.md`:
  - `cargo test -p platform-io --test wasapi_live -- --nocapture` (devices, tone through playback and device loopback, exclusive mode, reopen x many) and `cargo test -p net-vban`;
  - real device latency with `IAudioClient3` versus classic shared versus exclusive (the `detail()` string says which one a stream got, W2); is the "fill the buffer" playback policy (about two periods) acceptable or does it need a lower fill target;
  - process loopback (build ≥ 20348, §12.6): include and exclude, a browser (parent-PID root, W4), the channel counts other than 2; what the UI should offer on older builds;
  - VB-CABLE: the name pairing, the input/mic claim (W5), a second cable, VoiceMeeter's devices staying out; the "Virtual Audio Driver" speaker name is a guess (W5);
  - MMCSS "Pro Audio" actually applied to the mixer, net and WASAPI threads (`routerd` prints the outcome; Task Manager / `Get-Process` priority), and `timeBeginPeriod(1)` giving a 1 ms TX tick (`TxStats.max_tick_gap_us`; the Linux dev container saw 3–30 ms, a real host should stay near 1–2 ms; if Windows is worse, use a high-resolution waitable timer; N4);
  - DSCP actually on the wire with qWAVE (Wireshark `ip.dsfield.dscp`, with and without admin or a QoS policy);
  - the tray: engine auto-start, open and close the UI, "Quit tray and engine" (W8); the privacy hint when the microphone is blocked in Windows settings;
  - unplugging a USB device or changing the default device while a stream is open (W6, P10).
- [ ] **Wi-Fi**: real jitter and loss on 5 GHz; confirm the Fast (12 ms) and Medium (24 ms) presets; `WIFI_MODE_FULL_LOW_LATENCY` ping histogram with and without (§12.4).
- [ ] **Discovery**: mDNS between two machines and through an access point (multicast filtering); fallback beacon against VoiceMeeter peers; Android `MulticastLock` (not implemented, J7).
- [ ] **Android (§12.1–3, S8; needs J5 and J6 first, otherwise nothing can be installed)**; the step-by-step list is `docs/android-testing.md`:
  - playback-capture latency (click-loop probe), whether it opens at all, an app with capture disabled, the per-app filter (J2);
  - screen lock vs MediaProjection on Android 15 QPR1+ and older: does the banner say "App audio paused — tap to resume" and does the microphone keep going; consent again after a stop (J3);
  - OEM foreground-service kills with the screen off; the Wi-Fi low-latency lock effect on ping (§12.4);
  - AAudio: which of exclusive/shared and which preset each phone gives (the stream `detail()` says), the mono microphone into a stereo strip, `VoicePerformance` latency, headset/USB/Bluetooth routes (J1);
  - `Process.setThreadPriority` for the net threads (N4/J7); `cargo test -p net-vban` on the device.
- [ ] **Real pipeline latency**: the loopback test measured 24–30 ms (two Fast receive buffers, budget 70 ms) without devices, and `router-cli probe` measures the mixer path (C2) at ~8 ms for an 8 ms target. Device and OS buffers need the real backends (S5/S6, both written, neither measured on hardware); then run `router-cli probe <peer>` between two real machines.
- [ ] **`router-cli probe <ip>` against a real VoiceMeeter** (VBAN-SERVICE round trip, under the §12.5 interop item), and against a ReTAE on another machine over wired and Wi-Fi.
- [ ] **Equaliser view on a real machine (U13, U14)**: that the curve and spectrum move smoothly and cost little on a real GPU, that dragging a node is heard at once without clicks, that dynamic bands move as the sound suggests, and double-click and wheel Q with a real mouse and a touchpad.
- [ ] **Desktop UI on a real display (S7, U1–U9)**: build `router-ui` on Windows and on Linux with a GPU; run Wayland and X11. Check what no headless test can: that the window looks right (fonts, spacing, a 4K or high-DPI screen), the Rich and Eco frame rates and their CPU cost on a real GPU (on a virtual display with software rendering the console at 60 fps took about 56 % of a core in the app's own thread and 4 more cores in the rasteriser, which says little about a GPU), and that a minimized window really stops repainting (watch CPU/GPU; Wayland gives no minimized hint, U4). Try the faders and knobs (drag, Shift, double-click, right-click typing, U10), the position pad, the matrix drag, the send box and the narrow layout by hand, and touch input on a touch screen (a touch screen has no right-click, so typing and the FX settings need another way there). Run the tray's "Open UI" (W8) and "Start daemon" with a real `routerd`.
- [ ] **S9 on real hardware** (A8, N3, N7, R1–R3, Q1–Q2): a LAN-control pairing between two real machines (wrong code, expired window, restart, Windows firewall prompt for the control port); the adaptive jitter target on real Wi-Fi (does it rise on a bad network and fall back after a clean minute, are 96 ms and the thresholds right); VBAN-TEXT `Solo`, `Pan_x` and A/B routing against a real VoiceMeeter (the `Pan_x` range and the A/B mapping come from the public parameter list, N9), and `PeerText` to it; a long FLAC and WAV take on a real disk (R3), and that the files open in other players; Patchbay look and feel on a real display, a touch screen, and with a screen reader.
- [ ] Re-run the 16×16 bench on the target PC and an Android ARM phone (E2).
- [ ] Run `cargo test -p net-vban --test loopback -- --nocapture` on a real desktop: the mixer test should print no `NOTE: noisy host` and 0 underruns/overruns (N11).

- [ ] **Linux on real hardware (S5)**, with PipeWire and an actual card:
  - the VoiceMeeter ⇄ Linux table in `docs/interop.md` (also §12.5), measured with `router-cli probe <peer>`;
  - real device latency end to end, to decide whether a device-clocked master (P2) is worth building; `output_target_ms` of 8 ms may be tunable lower;
  - rtkit promotion for the net threads (P7; the mixer thread was promoted on Ubuntu 22.04);
  - the ALSA backend opening a `hw:` card directly (P6), including the 16-bit path (`alsa:default` through PulseAudio works, `docs/interop.md` §2);
  - unplugging a USB device while its stream is open (P10).

## Owner decisions waiting
- **J5**: get our Java into the APK by sending the feature to Makepad upstream, or by a post-build `uv run` script (javac + d8 + extra dex + apksigner)?
- **Opus recording**: is Opus-in-Ogg wanted, given it forces `libopus`/cmake? (WAV and FLAC are done and need no C code.)
- **LAN control scope**: is "paired controller can do everything `ControlApi` can" the intended trust model, or should pairing carry a read-only role? Should LAN control stay off until `--lan-control` is given (today's default)?
- **Pairing UX**: a runtime pairing window needs a CLI verb and a UI button; say which you want first.

## Software, not blocked
- [ ] **Built-in virtual devices ("Bx")**: VoiceMeeter Potato has three (B1 to B3) next to the attachable A1 to A5, and the same split exists on its strips. Our buses and strips are all "A" for now (NOTES U18); "B" is reserved. Needs a design: virtual strips/buses that are not tied to a hardware device and show up as devices to other apps on this machine (needs a kernel driver on Windows, PLAN §6). The B1 to B3 VBAN-TEXT routing flags of a VoiceMeeter peer are ignored (counted as unknown) until these exist; map them to the virtual devices then.
- [ ] **Limiter listening test**: look-ahead if the hard ceiling distorts bass; listen to it on real speakers. (Buses get no limiter, by decision; VoiceMeeter has none there either, NOTES U16.)
- [ ] **Listen to IntelliPan** (NOTES U21): brightness tilt, echo and chorus on a voice, next to VoiceMeeter's Color and Fx panels; the MODULATION pad follows a map measured on VoiceMeeter (NOTES U21) but was never heard by ear; the earlier "sounds different" report led to the click-train/sine/noise probes (delay range, oscillator speed and shape now match); after the 1 kHz listening report ("similar, still weak-ish, left and right out of step at the top left") the wet low-pass and the right half's bass boost were fitted; the second listening ("top left still a wave from right to left, real is aligned and coarser, both corners weaker") led to no channel lag, a linear delay read and 1.35 times the wet level; the third report (the lag is real but slight: 0 sounds inside the head, 0.30 / 0.33 turn too wide) set the lag to 0.10 turn (all by ear, not re-measured); the fourth ("closer, but the top corners are still softer and less bold at low frequencies than VoiceMeeter's; make ours 110 to 150 %") raised the wet strength with the height to 1.9 at the top (`MOD_STRENGTH_EXTRA`); listen again at the top left and top right, and tune `MOD_PHASE_*` and `MOD_STRENGTH` in `dsp/intellipan.rs`. The top right was raised twice by ear (`MOD_LOW_GAIN` 0.5, 1.0, now 2.0, "still too weak" after 1.0): listen again, and use the pad's right-click Bass box (100 % = as built, up to 400 %) and "Bass up to" (1000 Hz as built; the owner thinks VoiceMeeter's wobble is on lower tones, so try 150 to 400 Hz) to find the amount and corner that match VoiceMeeter's, then set `MOD_LOW_GAIN` and `MOD_BASS_HZ` to those and say which values they were. Also listen to the EQ master switch (strip EQ button left click) for a click while bands ring out. Still unmatched: the left oscillator's far sidebands, the second echo at the top right, the dead zone around rest, and whether an all-pass phaser exists (the notch spacing says no). Also listen for a click when the EQ cards re-sort (U13) and when presets (U20) are applied during playback.
- [ ] **Loop through VoiceMeeter, by ear** (2026-12-18 headless run, mock backend on this machine, Potato on 192.168.0.4 looping our "Stream1" back, Medium on both sides): a 1 kHz sine came back bit-clean for 40 s except one 2.1 ms dropout; bursts sent out and back measured 113.8 ms median (spread 2.9 ms, 15 bursts) between a local copy and the returned copy, which includes our 24 ms Medium buffer, the Windows-side buffer and VoiceMeeter's engine; ping 16/16 answered, p50 3.8 ms, p99 5.8 ms; return stream "103 frames/packet", lost 6 / late 6 / underruns 1 over about 8 minutes. Not yet done: a real device on both ends, and splitting the 113.8 ms into the Windows part and ours.
- [ ] **Finish the README**: `README.md` is a draft the owner is rewriting (its `DRAFT:` comments mark the gaps: motivation, screenshot, license). The name is settled: ReTAE, "Reroute & Tune Audio Engine" (NOTES A1).
- [ ] **Look at the UI on a real screen** (NOTES U23, U19): the footer status and Fold all's place, the folded columns (same order and meter height with and without the network tag, the icon device box), the wheel on a fader (3 dB a notch), the Patchbay drawers unrolling for source and bus cards, the Strips slides (fold, inspector, delete, a column shown again; is 0.2 s right?), the floating scroll bars (is the thin bar easy to find and grab at the window edge?), the routing overview under the console in a tall window (size, whether it is useful), the filled Phosphor icons' size next to the text; slow scrolling in every view (no wobble, no vanishing 1 px lines at 100 %, 125 %, 150 % scale), the meter's long vertical gap, the Mono/Solo/Mute order on strips, buses and Patchbay cards, the pad's settle zone (3.5 px) on "off". Listen to the Mono / R-L switch for a click (it cross-fades 5 ms). The top corners of the Modulation pad: the top left now matches VoiceMeeter's strength, the top right still sounds weaker, mostly in the bass; tune the wet low end at the top right (`dsp/intellipan.rs`).
- [ ] **Listen to the tone knobs** (NOTES U15) on a real signal and compare with VoiceMeeter's Bass/Mid/Treble; the maths are tested, the sound is not.
- [ ] **Say why nothing plays**: `StreamStats` (xruns, clock) of device streams are not in any UI or in `router-cli status`. Adding snapshot fields needs a `PROTOCOL_VERSION` bump.
- [ ] **`router-cli` cannot wire anything**: only the UI or a profile can assign sources and sinks. Add verbs for it.
- [ ] Interop polish: VBAN-TEXT from Windows is refused by default (A3) and PING0 does not advertise the TEXT feature bit; our PING0 puts a marker in a reserved must-be-zero field and sends an empty host name on Linux.
- [ ] UI traps: Simple-mode choices are remembered as list positions, so they shift when the list changes; the Peers quick connect enables no route (it says so); a Simple card whose device failed still reads as connected (it shows the error and "Disconnect").
- [ ] UI, stream setup (U12): show this machine's IP address in the Network view (needs a snapshot field); offer Opus only when the daemon has it; UDP port and VBAN on/off in the UI.
- [ ] ALSA device list: it opens every PCM while holding the control lock, shows duplicate names, and `sysdefault:CARD=…` and bare `default` ids fail to open.
- [ ] Show a failed or stalled device stream in the control plane after hot-unplug instead of `Running` (P10, W6; the backends already report it through `AudioStream::detail()`). Follow a changed default device and reopen (W6).
- [ ] Expose WASAPI exclusive mode as a `routerd` flag and a profile field (W9).
- [ ] Graceful "close UI" for the tray instead of `Child::kill` (W8, needs the shutdown command of C5).
- [ ] Packet-phase-independent fill estimate for the drift controller (D1): a step/phase tracker; Optimal only.
- [ ] Rebind sockets after errors (N5); per-interface beacon targets (N6).
- [ ] Ring size versus 8-channel targets (E1).
- [ ] UI: Wi-Fi RSSI and link speed in the Network view (needs a field in the snapshot, U8); a probe view (U8).
- [ ] `routerd` graceful shutdown on SIGTERM/Ctrl-C (C5).
- [ ] **Android, finish S8** (decisions for the owner are marked):
  - **Get the Java into the APK (J5).** Decide: ask Makepad upstream, or write the post-build `uv run` script (javac + d8 + add dex + apksigner). Then `cargo makepad android build` must be shown to succeed; it has not been run.
  - **Write the Makepad screen (J6)** over `android-app::view_model`: add `makepad-widgets` pinned to `60abec8b…` (Makepad 2.0 script DSL), call `glue::init` once the Activity exists, `glue::set_ui_visible` from the lifecycle, and draw `Screen` (Simple cards, banner, meters). The sandbox must be allowed to build Makepad's git checkout, or build it yourself.
  - Battery-optimisation prompt and the OEM "don't kill my app" page (PLAN §6.3 step 6); `MulticastLock` while discovery runs (J7); an app picker in the Send card that uses `apps()` and `PlaybackCaptureFilter::OnlyUid`.
  - Recording to `getExternalFilesDir` (J9): the recorder exists now; wire the directory and add a Record button to the Makepad screen.
  - The sandbox's permission classifier refused `cargo install cargo-makepad` and building the Makepad git checkout (both run external code). Do not retry them from a container; the local agent or the owner runs them.
- [ ] **S9 follow-ups, software only** (what S9 left; all can be done in a container):
  - Opus-in-Ogg recording behind the `opus` feature (R1); FLAC `STREAMINFO` MD5; show `recorder_overruns` in the UI (R2).
  - A runtime way to open a LAN pairing window (CLI verb such as `router-cli lan pair-open`, a UI button) instead of only `routerd --pair` at start (A9); list and revoke paired controllers; auto-reconnect for a `RemoteControl` client after the 300 s idle drop; advertise the control port in mDNS (TXT `ctrl_port`).
  - A `router-cli` verb and a UI box for `Command::PeerText` (N7).
  - Patchbay: reorder bus cards, pick a wire over a card (Q2); decide what `smooth_transitions` should do or remove the flag.
  - Android host: pass `DaemonConfig::recordings_dir` from `glue::app_dir(true)` (J9).
- [ ] **Hand-off for the local agent**: run these first on the real machine and report anything that differs from the container (see `docs/windows-testing.md`, `docs/android-testing.md`, `docs/interop.md`):
  ```bash
  cargo test --workspace
  cargo test -p audio-engine -- --nocapture
  cargo clippy --workspace --all-targets -- -D warnings
  cargo fmt --all -- --check
  ```
  Then the hardware items above, then try the new S9 features by hand: `routerd --lan-control --pair` on one machine and `router-cli pair <host> <code>` / `router-cli --lan <host> status` from another; the Record button with `--record-format flac` (open the file in a player, `flac -t`); Simple mode "Receive" over real Wi-Fi with adaptive on; the Patchbay layout in a real window (drag a card, drag a wire, watch Rich vs Eco on a real GPU).
