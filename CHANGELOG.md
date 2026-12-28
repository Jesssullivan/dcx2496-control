# Changelog

## Unreleased

- Helper build 18, version 0.1.17, previews an output EQ proposal against a
  saved snapshot. The AU and CLI share the typed planner (TIN-5385).
- Helper build 17, version 0.1.16, displays the captured DCX output banks and
  their predicted EQ curves. Crossover, delay and limiter values accompany
  each reviewed output (TIN-5385).
- Helper build 16, version 0.1.15, adds the O4 vocal EQ editor to the Logic AU.
  It stages one bell or shelf against a fresh capture and retains the original
  rollback when the operator keeps a verified edit (TIN-5385).
- Let a cut lift toward 0 dB, flat, in one apply, and let an output gain
  rise to +3 dB (TIN-5385). Jess chose "Also allow +3 dB O4 gain" on
  November 29 so the practice-room O4 vocal cuts could come off. The
  3 dB step now counts only a rise above unity, plus any limiter threshold
  rise. The output gain ceiling is +3 dB, default and maximum. Input gains
  stay at or below 0 dB, EQ stays cut-only, and snapshot, rollback and
  readback are unchanged. The profile chain planner follows the same rule,
  so a release toward flat is one step.
- Model the linked O1 low-pass and O2 high-pass crossover corners
  (TIN-5385). On November 16 apply 4 wrote the O2 high-pass and the device
  moved the O1 low-pass with it, so the readback failed containment. The
  planner now predicts that move, and the same plan from `b31a7e38`
  expects `e2088871`, the image the device returned. A plan may write both
  sides of a linked pair at one corner, listed under `linked_writes`, so
  the sub low-pass on O3 can move with the O4 Alto high-pass when the plan
  names both. A predicted move of an active partner the plan does not
  address is refused with a message that names the partner and its corner.
  Two sides at two corners stay refused. The plans are in
  `docs/plans/linked-corners-fa3b05b4`, and pairs no device event shows are
  listed as not yet read in `docs/typed-writes.md`.
- Let a typed write switch one output's limiter off and back on (TIN-5385).
  Legalab ruling 105: "Remove it today". Ruling 108, Linear TIN-5385
  comment `15475103`, asks for the software to do it. The plan addresses
  only that output. The switch is not counted in the gain step, and
  `write plan` states it under `limiter_switches`. Whether the device links
  the O1 and O2 switches is untested. The apply readback admits the
  partner unchanged or at the written value, and names the second under
  `device_moves` as `o1_o2_limiter_link_untested`. The rollback readback
  does not admit it.
- Keep the room receipt after a clean periodic read failure in helper build
  15 (TIN-6964). Ruling 70 of TIN-5385 comment 50be9d3b asks for it. Before, every failed
  periodic read invalidated the receipt at once, so about 2 agent passes in
  280 were refused on November 16. Now an empty or partial Dump0 or Dump1
  timeout, or a Search timeout or transport failure, with a verified close
  keeps the last good receipt. The next read is due three seconds later,
  within the existing caps. The receipt keeps its capture time, and the
  heartbeat still ends it sixty seconds after that capture. Its `expiresAt`
  is clamped to the latest whole millisecond that reads back no later than
  that limit. An unknown or failed close, a validation failure, any other
  failure, a device operation or a spent retry cap still invalidates it at
  once. A retry of an empty dump timeout leaves its backoff count alone. At
  most three run under one kept receipt, and the fourth ends it and takes
  the normal backoff. Partial and Search retries still count toward their
  caps of three, so a burst of three inside one receipt lifetime stops reads
  for the cooldown, no sooner than six seconds after the first. When a
  device operation ends the kept receipt before the schedule records the
  read, the read takes its normal delay, not the spaced retry. Helper build 15 is version 0.1.14.
  It also carries the failed window bytes below.
- Allow the device to set Dump0 byte 101 from 0 to 1 in a typed write.
  TIN-6805 tracks it. Legalab ruling 69, Linear TIN-5385 comment `50be9d3b`:
  "Yes, value 1 only (Recommended)". `ALLOWED_DEVICE_MOVES` holds that one move
  with its exact before and after values. It counts only when the Dump0
  trailer keeps its modulo-128 balance and the plan holds a
  typed-write-lane address. Containment, `write verify`, the apply readback
  and the rollback readback then pass, and each receipt lists the move
  under `device_moves`. Value 2 or any value but 1, a move from 1 to 0, an
  unbalanced trailer, carrier 108 bit 0 set or moved in either snapshot and
  any other unplanned byte still fail. PEQ, O4 mute and routing plans keep
  exact equality.
  `readback_matches_desired` and `equals_baseline` stay exact digest
  equality. A rollback readback that keeps the byte at 1 now ends
  `rolled_back` with `equals_baseline: false` and the move listed. Legalab
  ruling 89, Linear TIN-5385 comment `38e47c36`: "Yes, and the receipt says
  so (Recommended)". The `post_apply_state_uncertain` and
  `post_rollback_state_uncertain` receipts print `device_moves: null`.
  `pa_leg_replay_compliant_write_is_contained_and_verified`
  runs by default and passes.
- Pin the PA-leg write containment gap with tests. TIN-6805 tracks it. The
  tests replay the 2026-10-20 PA-leg plan on a synthetic baseline. The apply frame
  addresses only the five planned fields. The linked O3 low-pass move at
  Dump1 205 and 212 is contained today. Dump0 101 is the one byte that
  containment still flags, so a repeat ends `rollback_required`. Any other
  device move stays uncontained. An ignored test states acceptance 1 and
  fails until Dump0 101 has a containment rule. No source behaviour changed.
- Keep the bytes of a failed approved read window (TIN-6964). Three fault
  shapes stayed unexplained because failure records kept no bytes. When a
  `room-refresh` Search or dump exchange fails, `dcxctl` writes one
  `dcx.failure-window-bytes/v1` line to stderr. It holds the failure kind,
  the first 128 bytes read after that request, in hex, and the total count.
  The helper keeps that stderr in its private failure record. The stdout
  envelope, the room receipt and helper status carry no bytes. A success
  writes no line. The helper now also removes private records older than
  seven days before it writes the next one, beside its cap of eight. The age
  cap trusts each record's modification time, so the count cap of eight is
  the hard bound. The read path is unchanged. Apply and rollback emit no
  bytes. Helper build 14 is unchanged. Helper build 15 carries it.
- Discard one stale Search reply ahead of a dump (TIN-6964). On November 15,
  2026, at 22:32:59Z, a 26-byte frame arrived where the 1015-byte Dump0
  belongs. In a Dump0 or Dump1 window the carrier now discards one complete
  Search reply that validates for the bound device and keeps waiting for the
  dump inside the same deadline. A second one, or any other frame, still
  fails validation. No request is written again. `room-refresh` output adds
  `staleSearchRepliesDiscarded` with `dump0` and `dump1` counts, also when a
  carrier error follows the discard. Helper build 14 accepts output with or
  without it. The dump reads in apply and rollback readback use the same
  carrier and may discard one Search reply too. They stay read-only and no
  write is replayed.
- Add preset-bound room expectations (`dcx.room-expectation/v2`, TIN-5385
  step 6). One declared file per DCX preset binds `presetId`, `presetDigest`,
  `dcxBlockDigest` and the approved snapshot. Its comparison and receipt
  (`dcx.room-verification/v2`) name no scene, so the agent admits any scene
  revision that compiles to the same preset and `dcx` block. v1 files,
  comparisons and receipts are unchanged. An unapproved file compares
  offline but cannot be bound or refreshed. Declared files for
  practice-room (`20a5b485`, approved) and jbl-protected (`0b1f125a`,
  unapproved) live in `fixtures/room-expectations/`.
- Rearm the periodic room reader after a partial dump (TIN-6964). On
  November 13, 2026, one Dump1 timeout after 491 bytes stopped periodic reads
  until another capture cleared it. A verified-close Dump0 or Dump1 timeout
  after some bytes now retries on the next period. Three in a row stop the
  reader with a visible reason. A partial dump with an unknown close still
  stops it at once.
- Keep the DCX Logic Helper to one window (TIN-6964). On November 11, 2026,
  five `tinyland-dcx://verify-approved-room` opens left six windows in one
  process. The scene is now a unique window, and the app delegate hands each
  URL to the one model, so a refresh needs no open window. The six windows
  shared one model and one runtime, so they never ran more than one periodic
  reader. A process-wide reader claim is added only as a defensive guard.
- Add output profile chains: `dcxctl profile plan|verify` (offline) and
  `profile apply` (`typed-write-live` only) move one output to a Legalab
  `DcxOutputProfileV1` (fixture `fixtures/profiles/LEGALAB-dcx-o4-vocal-1dc18140.json`)
  through an ordered chain of `write apply` transactions, PEQ, gain and
  crossover only (Legalab `dec-scene-dcx-apply-20261021`). Each step keeps
  the write policy (3 dB summed rise, 0 dB ceiling, cut-only, 5/3
  remote-mode writes), a cut band is retuned only from 0 dB, bands enter
  and leave the active set safely, and each step carries its predicted
  digest and exact rollback. Apply re-plans, requires the reviewed
  `chain_id`, and stops at the first step that does not verify.
- Refuse a PEQ band count above 8 on every apply carrier (core guard) and
  in `write plan`, and cap feedback notches at band 8: the device stored
  band 9 but refused the count twice on 2026-10-21 (`MAX_ACTIVE_PEQ_BANDS`).
- Document why there is no preset store, recall or directory command: none
  of the public sources read gives those frames (agent note 2026-10-21). The
  note records the sources and claims, the AUTO-STORE persistence path, and
  the design a future `dcxctl preset` would follow. It also gives an
  attended probe: a front-panel store checked by G1 snapshots, with no
  direct-parameter write, then a passively tapped DCX2496 -> PC sync by the
  vendor editor (its own decision).
- Repeat a failed post-apply readback only as a fresh read-only snapshot:
  `write apply` and `control apply` retry a readback that failed in
  transport or read (and closed verified) as one ordinary complete G1
  snapshot on a fresh session, 20 s later and only while it fits the
  existing 150 s apply envelope (usually one retry, two if the first fails early; ceiling three
  readbacks; fixed constants), never re-sending a write frame. Validation,
  mismatch, remote-mode, budget, close and open failures are not retried;
  if every readback fails the result is unchanged (`rollback_required`,
  `post_apply_state_uncertain`, `readback: null`). Apply output gains
  `readback_attempts`, sanitized `readback_failures` and
  `readback_retry_stop`.
- Model the observed linked O3/O4 crossover: an O4 high-pass frequency
  write, on a baseline holding O3 low-pass frequency at the same code, also
  moves O3 low-pass frequency to the written code (2026-10-20 PA leg). The
  desired snapshot and rollback expect it, `write plan` lists it under
  `linked_effects`, and `write verify` / `control verify-containment`
  report it under `linked_changes` instead of as uncontained; any other bit
  or code stays uncontained. The reverse direction is reported as
  `inferred_unverified`, never expected and never contained. A follower move
  on an active filter needs both protection consents, and a plan writing
  both fields of a linked pair is refused.
- Typed writes are no longer offline-only by ruling: Legalab
  `dec-dcx-attended-software-writes-20261019` admits attended software
  writes (at most 5 remote-mode writes per apply, 3 per rollback);
  `typed-write-live` stays off in unattended builds.
- Add typed parameter writes, offline planning only pending an operator
  ruling: `dcxctl write show|plan|verify` (offline), and `write
  apply|rollback` only behind the non-default `typed-write-live` feature,
  which no shipped binary enables (Legalab D5, front-panel entry, stands for
  device writes). `write apply` rebuilds its carrier from `--write-plan`
  under the same flags; both live commands exit non-zero unless the readback
  verifies. A strict `dcx.write-plan/v1` lists
  typed changes (PEQ band, PEQ on/off and band count, crossover, output gain,
  mute, polarity, delay, limiter, input A-C gain, and an O3/O4 source behind
  two consents). The dry-run `dcx.write-transaction/v1` prints the exact
  frame bytes, the dump offsets each value lands at, and the apply/rollback
  carriers. Policy refusals cover O5/O6 (never addressed; every plan refused
  while either reads unmuted), unmute, routing or loosening an active
  high-pass without consent, a summed level rise (gains, thresholds,
  effective PEQ band gains) past +3 dB, a level rise past 0 dB, limiter
  switch-off, EQ boosts, more than 16 actions, and carriers out of the safe
  in-frame order or (rollback) not its exact reverse. Moving or reshaping an
  active PEQ cut spends its released depth from the rise budget. `control
  apply|rollback` refuse typed-write-lane carriers (typed fields and O1-O3
  mutes); PEQ-only and O4-mute carriers stay under the core rules only.
  The reviewed allowlist gains the O1-O3 mutes, the O1-O4 gain, delay,
  crossover, limiter and polarity rows, and the input A-C gains, transcribed
  from the pinned DuinoDCX tables and pending named-device readback. Core apply
  carriers now refuse level rises past unity or +3 dB, limiter switch-off,
  and typed-write-lane actions while O5/O6 read unmuted, for every lane.
- Never unmute O5/O6 on any lane: every apply and rollback carrier refuses an
  O5/O6 mute value other than 1 (`ReservedUnmute`), so `control
  apply|rollback`, `write apply|rollback` and the Apple helper cannot send
  one, and a plan that mutes a live O5/O6 cannot be staged (its exact
  rollback would unmute). `routing desired-profile --o5-mute|--o6-mute`
  accept `on` only. The routing and write pipelines use the new
  `fixtures/snapshots/SYNTHETIC-reserve-muted-snapshot.json`. See
  `docs/typed-writes.md`.
- Give the rollback identity step the same paced Search qualification as
  snapshot and apply: a fresh rollback session now replays empty Search
  timeouts (attempt one immediate, five-second cadence, at most ten replays)
  before the inverse write, instead of failing on one unanswered Search. Partial
  or invalid responses stay terminal, and the rollback envelope is now 90 s.
- Admit the MVP routing set under `dec-autonomous-muted-bench-20261007`: the
  O4/O5/O6 mutes, the O4 and O3 sources, and the setup input sum (off or A+B
  only), with a closed `dcx.desired-routing/v1` profile, `dcxctl routing
  desired-profile|inspect`, fixed apply order (mutes, input sum, sources) and
  reverse rollback. Input C, Mute Outs, crossover, the O1/O2/O5/O6 sources,
  the O1-O3 mutes, and every other setup address still fail closed.
- Surface O4 feedback notch plans in Logic (bridge `dcx.logic-bridge/v2`):
  Swift `dcx.desired-profile/v2` and `dcx.semantic-diff/v2` validation that
  mirrors the Rust core, an offline helper `feedback.notch.plan` request that
  runs `feedback import|plan|desired-profile` against the helper's raw
  snapshot, and an AU notch list with explicit staging. Fixture parity with
  dcxctl is checked in `//:check`.
- Carry a selected notch measurement file byte for byte from the AU (a
  leading UTF-8 BOM was dropped, so `source_digest` no longer equalled the
  file's digest), and widen the read-only Pending Changes AU parameter from
  0-1 to 0-47 so a v2 bank diff stays inside its declared range.
- Refuse every apply plan whose desired state newly activates a PEQ band that
  holds a stored boost (gain code above 150), by turning PEQ on or raising the
  band count, under every policy including `--allow-enable-operator-bands`.
  The check runs after every ordered action and every rollback step, not only
  on the final state, and an active operator boost may not be moved or
  reshaped (`ActiveBoostReshaped`).
- Restrict `dcx.desired-profile/v2` to O4, the planner's only target.
- Add offline `dcxctl control verify-containment` and the
  `scripts/serial-probe.sh` bench harness, which now exits non-zero when any
  bit changes outside the projected addresses and touched dump trailer (a
  shared 7-of-8 carrier byte admits only the plan's own bits).
- Bump the Apple helper and AUv3 bundle version to 0.1.2 (3).
- Record the first named-device O4 PEQ round trips: the Dump1 trailer balance,
  band-count ordering, and O4 PEQ on/off, count and band 1 locations read back
  exactly and rolled back to the original snapshot.
- Add static feedback suppression for O4: `dcxctl feedback import|inspect|
  plan|desired-profile`, digest-bound ring-out/REW measurements, and a pure
  notch planner that writes only cut-only bells above the operator's bands.
- Generalize the reviewed writer to PEQ on/off, band count, and all nine PEQ
  bands of every output from the transcribed DuinoDCX layout, with domain
  checks, cut-only apply admission, reverse-order rollback, and the Dump1
  trailer balance as a named hypothesis. Add `dcx.desired-profile/v2`.
- Report Identity Search qualification counts from its exact Rust error format.
- Preserve snapshot failure stage and explicit cleanup failure through one
  transaction `Capture(...)` envelope, retaining bounded inspection and unknown
  classification for unsupported formats.
- Distinguish bundled child launch failures and output-limit failures from
  malformed responses without automatic retry or recovery-state completion.
