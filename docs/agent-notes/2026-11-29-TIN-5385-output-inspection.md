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
