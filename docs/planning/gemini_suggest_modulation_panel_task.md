Task: Upgrade the 2D Modulation DSP engine to match VB-Audio Voicemeeter’s IntelliPan Modulation FX behavior.

1. Coordinate System & Non-Linear Scaling:
    - Treat the 2D pad as normalized coordinates x ∈ [-1.0, 1.0] and y ∈ [-1.0, 1.0], with (0, 0) as bypass/dry.
    - Calculate radial distance from center: r = min(1.0, hypot(x, y)).
    - Apply a deadzone for r < 0.05 (100% dry).
    - Use an exponential curve (depth = pow(r, 2.2)) so the inner 25% of the pad feels subtle, while the outer edges become extreme and aggressive.

2. DSP Architecture (Modulated Delay Line with Feedback):
Implement a stereo LFO-modulated fractional delay line (using cubic or linear interpolation) with a feedback path:
    - Y-Axis (y from -1.0 bottom to +1.0 top) — Effect Character (Chorus/Phaser vs. Fast Pitch Modulation):
        - Bottom (y < 0): Longer base delay (10ms – 25ms), slow LFO rate (0.2 Hz – 2.5 Hz), producing lush chorus and slow sweeping comb-filtering/phasing.
        - Top (y > 0): Very short base delay (1ms – 6ms), fast LFO rate (4 Hz – 35 Hz), creating rapid pitch vibrato, FM-style warble, and robotic/alien modulation.
    - X-Axis (x from -1.0 left to +1.0 right) — Feedback & Resonance:
        - Right (x >= 0): feedback = 0.0 (clean, simple modulation / pure vibrato / standard chorus).
        - Left (x < 0): Scale feedback from 0.0 up to 0.88 (with soft-clipping tanh() inside the feedback loop to prevent blowup). This creates intense metallic flanging, hollow tube resonance, and sci-fi voice textures.
    - Wet/Dry Mix:
        - Scale wet from 0.0 at center to 0.5 at r = 1.0 when y <= 0 (maximizing comb-filter phase notches), and up to 0.85 - 1.0 wet at the top-right (x > 0, y > 0) so pure pitch modulation dominates without the dry voice masking it.
