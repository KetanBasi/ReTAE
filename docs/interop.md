# Interop and Linux backend results

What has been checked, where, and what is still waiting for real machines. `PLAN.md` §11 S5 and
§12 define the checklist; `TODO.md` holds the hardware-blocked items. Fill the tables in as you
run them and keep dates and versions, because VoiceMeeter and Windows change between releases.

## 1. VoiceMeeter ⇄ Linux checklist (receive direction run, send direction not yet)

**Status (2026-12-08):** VoiceMeeter → Linux works with Voicemeeter Potato 3.1.1.3 (wired or
Wi-Fi on the Windows side not recorded). Linux → VoiceMeeter audio has not been tried. The runs
needed a Windows machine with VoiceMeeter and a Linux machine on the same LAN.

What this VoiceMeeter put on the wire (60 s, two streams, Int16 stereo at 48 kHz):

* **103 frames per packet** (412 B payload), counter without a break.
* **Bursts of 5 packets** (96 % of bursts; the rest 3, 4 or 6) with **5 to 25 ms of silence**
  between them, 10.5 ms on average. 8 % of pauses were 15 ms or longer.
* Audio comes from an ephemeral source port, a different one per stream.

Measured here with `routerd --backend mock` (no sound card involved): both streams received,
mixed and sent on to a recorder on the same machine, so this covers the network and mixer path
but no output device.

| Receive setting | Result |
|---|---|
| Medium (24 ms) | 10 min, both streams: 225000 packets out each, 0 counter breaks, no new loss or underrun; the 1 kHz tone came out without a single defect, same RMS as sent (load average about 5) |
| Fast (12 ms), fixed | damaged or silent about 5 % of the time (5.4 % replaying a capture through the final code): this sender's pauses do not fit in 12 ms |
| Fast with the automatic buffer (Simple mode) | target rose to 18–24 ms; a few glitches in 150 s, none after the first minute, then it starts to step down again |

The desktop UI was tried on a virtual display against the same router: Simple mode listed
`Stream1 from <windows-ip>` by itself, one click on Connect played it into the chosen (mock)
output, and Expert mode's meters followed.

The Windows side of ReTAE (S6, `--backend wasapi`) is just as unproven and shares this blocker, so
the same session can also run the ReTAE ⇄ ReTAE and ReTAE ⇄ VoiceMeeter rows with ReTAE as the
Windows endpoint. The Windows-only checklist is in `docs/windows-testing.md`.

Setup:

1. On Windows, set VoiceMeeter's main sample rate to 48000 Hz (other rates are dropped, and
   nothing says so). In the VBAN window add an outgoing stream named `Stream1` to the Linux
   machine's IP, port 6980, 2 channels, 16-bit, and an incoming stream named `Stream1` from that
   IP. Do not route the incoming stream back into the bus you send.
2. On Linux, allow the port if a firewall is on
   (`sudo ufw allow from <lan>/24 to any port 6980 proto udp`), then build and start:
   `cargo build --release -p routerd -p router-ui -p router-cli --features routerd/linux-audio`,
   `./target/release/routerd`, `./target/release/router-ui`.
3. In the UI's Simple mode. Receive: "Listen to" = `Stream1 from <windows-ip>` (it appears once
   VoiceMeeter is sending; **not** "Any sender", which refuses it), pick the output, buffer
   Medium. Send: pick the microphone, "another machine", type the Windows IP.
   `router-cli status` lists senders that are arriving and unassigned, with their sample rate.
4. For each row, play a 1 kHz tone at the sender and listen/record at the receiver. Wireshark
   (`udp.port == 6980`) shows what is on the wire.

| Direction | Format | Frames/packet | Plays correctly | Latency (`router-cli probe <peer>`) | Date / versions | Notes |
|---|---|---|---|---|---|---|
| Linux → VoiceMeeter | Int16 | 128 | | | | |
| Linux → VoiceMeeter | Int16 | 256 | | | | |
| Linux → VoiceMeeter | Float32 | 128 | | | | |
| Linux → VoiceMeeter | Float32 | 256 | | | | |
| VoiceMeeter → Linux | Int16 | 103 (its choice) | yes, at Medium | ping round trip p50 4.2 ms | 2026-12-08, Potato 3.1.1.3 | see above |
| VoiceMeeter → Linux | Int16 | 128 | | | | |
| VoiceMeeter → Linux | Int16 | 256 | | | | |
| VoiceMeeter → Linux | Float32 | 128 | | | | |
| VoiceMeeter → Linux | Float32 | 256 | | | | |

Also record (PLAN §12.5):

| Question | Result |
|---|---|
| Does VoiceMeeter answer our VBAN-SERVICE ping (`router-cli probe <windows-ip>`)? | Yes, 10/10 (2026-12-08). Its reply has the reply bit in header byte 5, comes from port 6980 and carries **counter 0** instead of echoing ours |
| Is the PING0 layout in `net-vban/src/service.rs` accepted (no "unknown" fields in VoiceMeeter's list)? | It answers our ping, and its reply parses (`Voicemeeter Potato`). How its list shows us was not checked |
| Do our VBAN-TEXT commands (stream `Command1`) change a VoiceMeeter strip gain? | |
| Do we decode its audio at Int24? | |

Int24 is listed in §12.5 but not in the S5 checklist; try it if the rows above pass.

## 2. What was verified on a Linux desktop (Ubuntu 22.04, 2026-12-07)

PulseAudio 15.99.1 owns the sound cards; PipeWire 1.4.11 runs beside it with no devices, so
`--backend auto` takes ALSA and the router uses `alsa:default`. The peer was an independent
VBAN script on the same machine (loopback, not the LAN), and audio went to and from a null sink.

| Check | Result |
|---|---|
| Receive, steady sender, Int16 stereo 256 frames, Fast | 10 s: RMS 0.353, 1 kHz, no gaps or clicks |
| Receive, bursts of 3 packets, Fast | 40 s: gaps only in the first 0.5 s (rhythm being learned), then none |
| Receive, bursts of 4 packets, Medium | 20 s: 0 lost, 0 underruns, no gaps |
| Send, PulseAudio source → ALSA capture → VBAN | 48000 Hz, 128 frames, Int16 stereo, counter continuous |
| 5 minutes in both directions at once, load average 5–7 | Send: 117000 packets, 0 counter breaks, gap p99 3.2 ms, worst 21 ms. Receive (Fast, adaptive off, 56250 packets): 30 lost, 29 late, 7 underruns |
| Output clock correction on the sound card | settles near +14 ppm |
| Output clock correction on virtual sinks (null sink, `snd-aloop`) | −470 ppm to the −1000 ppm limit: these sinks do not run at 48 kHz, so do not judge drift on them |

The 5-minute and burst runs predate the final changes to the burst rule, which were checked in
simulation and unit tests only.

Desktop notes: with PulseEffects running, new streams are moved through it (extra delay and EQ);
exclude `routerd` in its settings. `alsa:default` records PulseAudio's default source; set
`PULSE_SOURCE=<name>` when starting `routerd` to pick another.

Not proven by this: anything involving VoiceMeeter, a second machine, a real card opened
directly, or latency.

## 3. What was verified in the development container (Linux, no sound card)

Environment: PipeWire 1.0.5 and WirePlumber running headless, null audio sinks standing in for a
sound card, `pw-cat` as an independent client. This proves the **graph** behaviour of the
backend. It proves nothing about a real card's buffers or latency.

| Check | Result |
|---|---|
| Enumerate sinks and sources with direction, channels and the default | passes (`platform-io/tests/pipewire_live.rs`) |
| A tone played through the engine to a sink arrives intact through that sink's monitor | passes: RMS 0.354 (expected for a 0.5 sine), 1000 Hz, 0 xruns |
| Virtual input (`Audio/Sink`) and virtual mic (`Audio/Source`): another program plays into one and records from the other | passes: RMS 0.354, 1000 Hz |
| Capture one application among two that play to the same sink | passes: 440 Hz heard, the 2 kHz program does not leak in |
| Close and reopen a stream five times, ports returned to the pool each time | passes |
| Failed opens give the port back and name the reason | passes |
| The same through the whole daemon (`routerd/tests/pipewire_e2e.rs`: commands in, tone out of the virtual mic) | passes |
| ALSA fallback: lists devices, refuses virtual and loopback endpoints, returns ports on failure | unit tests pass; no ALSA card to open here |

How to run them (a PipeWire server and WirePlumber must be running; each test prints `SKIP:` and
passes when there is none):

```bash
cargo test -p platform-io --features pipewire,rt --test pipewire_live
cargo test -p routerd --features pipewire,rt --test pipewire_e2e
```

Not proven here, and listed in `TODO.md`: round-trip latency through a real device, real-time
priority through rtkit (the container has no rtkit), behaviour when a USB device is unplugged
while open, ALSA with a real card, and every row of section 1.

## 4. Behaviours worth knowing

* **Virtual mic class.** The virtual mic is an `Audio/Source` node marked `node.virtual`, not
  `Audio/Source/Virtual` as `PLAN.md` first said. On PipeWire 1.0.5 the `…/Virtual` class never
  gets its capture ports (`pw-loopback` shows the same), so WirePlumber cannot link anything to
  it. Programs see it as an ordinary microphone named "ReTAE Virtual Mic N".
* **A session manager is required** (WirePlumber or PipeWire-Media-Session): it links device
  streams to their device and other programs to our virtual nodes. Without one, nothing is
  linked and no audio flows. (Per-application capture creates its own links, but the program
  being captured still needs the session manager to start playing.)
* **Minimum PipeWire is 0.3.49** (Ubuntu 24.04 and newer; 22.04 ships 0.3.48 and is not
  supported).
* **`pw-cat` in PipeWire 1.0 reads and writes through libsndfile**, so tests feed it WAV files.
