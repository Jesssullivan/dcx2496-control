# Output EQ inspection

Jess asked to view live DCX EQ by channel under TIN-5385. The AU requests one
full snapshot when someone opens **Inspect channel EQ**. The helper supplies
the same snapshot projection as `dcxctl write show --eq-curves --snapshot`.
Selecting a different lane reads the captured result. The digest binds the
returned state to that capture.

The model sums enabled PEQ sections at the DCX frequency codes. Crossover,
delay and limiter settings appear as decoded fields alongside the plot. The
pressure response in the room still requires a measurement. Input EQ, dynamic
EQ and compressor controls have no reviewed addresses. Build 17 has its own
version so the build 16 candidate retains its artifact identity.

Native source qualification uses the PZM build lock under
`dec-autonomous-muted-bench-20261007`. The target is the exact arm64 source
archive. Scratch compilation and fixture tests end with removal of the
wrapper's temporary directory. This path has no audio or installation step.

## Saved O4 readings

The archived complete snapshots saved November 16 at 20:12:11 UTC and
November 18 at 20:27:40 UTC decode to identical O4 fields. Their O1 and
O2 output records differ. The second snapshot matches the digest in the
November 27 20:45:03 UTC PZM room receipt. That receipt now records
`periodic-reads-stopped: periodic-read-failed`. The archive establishes
the settings below for the saved images. Current room readback remains open.

| Band | Filter | Frequency in hertz | Gain in decibels | Q or shelf slope |
|---|---|---:|---:|---:|
| 1 | Low shelf | 140.50 | -12 | 12 decibels per octave |
| 2 | Low shelf | 198.70 | -15 | 12 decibels per octave |
| 3 | Bell | 654.01 | -6 | 6.31 |
| 4 | Bell | 3392.61 | -9 | 0.89 |
| 5 | High shelf | 7561.35 | -12 | 12 decibels per octave |
| 6 | Bell | 1053.28 | -5 | 2.00 |
| 7 | Bell | 424.08 | -5 | 1.26 |
| 8 | Bell | 2791.70 | -6 | 7.94 |

Using the full November 18 image, the predicted PEQ magnitude ranges from
-27.0 to -4.7 decibels over 20 to 20,480 hertz. Examples include -15.35
decibels at 160 hertz, -9.61 at 640 hertz and -9.72 at 2,560 hertz.
The calculation covers the shared DCX O4 bus. The DSP1124P filter settings
and measured acoustic response remain unknown. Raw snapshots and complete
digests stay in the private archive.
