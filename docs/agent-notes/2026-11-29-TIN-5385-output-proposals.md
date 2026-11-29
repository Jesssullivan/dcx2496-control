# Output EQ proposals

Jess requested graphical per-lane EQ and shared agent APIs under TIN-5385.
The AU submits each proposal through the existing profile diff permission.
The helper loads the original private snapshot by digest and calls
`dcxctl write eq-preview`. The result contains a predicted PEQ curve,
the planner's field changes and the operation available for that output.

O1 through O4 use `plan_writes` with its default protection policy.
A refused plan and either reserved output carry only a hypothetical curve.
The proposal has no mute, routing, limiter, crossover or gain-stage operation.
The AU can copy the snapshot-bound proposal. Its existing bounded O4 audition
still owns Keep and Undo. The proposed curve describes modeled PEQ settings.
A live readback and measured acoustic response remain separate.
