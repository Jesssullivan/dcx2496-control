# dcx2496-control

Typed, fail-closed control for the Behringer ULTRADRIVE PRO DCX2496 in
Tinyland's Legacy Audio Lab.

The Rust core decodes bounded protocol frames, validates complete snapshots,
imports Room EQ Wizard Generic EQ text, maps one reviewed O1/PEQ9 change, and
builds immutable apply and rollback plans. `dcxctl` is offline by default. Its
macOS `live-control` feature holds one exact 38400 8N1 callout session and
exposes only typed discovery, remote-mode, Dump0/Dump1, and direct-parameter
operations. `live-discovery` remains a compatibility feature name.

There is no port enumeration, server, arbitrary-frame input, generic byte-write
surface, MIDI-to-device mapping, or automatic project-recall apply.

Source checks use the pinned Nix-bound Bazelisk through Just locally by default,
with two action/test jobs on an admitted host. `just build`, `just test-unit`
and `just bazel-check` select that lane and print `local, non-qualifying`:
their results are not REAPI or flywheel evidence. Each Bazel server exits
after 120 s idle (`startup --max_idle_secs=120` in `.bazelrc`).
`just remote-build` and `just remote-test` require `DCX_REAPI_EXECUTOR` and an
absolute external `DCX_REAPI_CONFIG` rc for operator authentication and
executor properties.
Unavailable remote actions fail without local fallback. Runtime rc content is
not printed; ambient rc is excluded. GF enrollment is deferred. Hosted advisory
provides formatting, shell/workflow/schema and lockfile feedback only.
On a host with a tight boot disk, set `DCX_BAZEL_OUTPUT_USER_ROOT` to an
absolute writable directory on another volume; Bazel output bases, its
repository cache, `TEST_TMPDIR` and the native SwiftPM scratch then live there.

Record the host, exact revision, command and executed/skipped targets. Cache
hits and source passes do not establish new remote execution, a signed artifact,
Logic/helper/serial behavior or named-device qualification. `just check` retains
the separate Cargo source checks.
Just also bounds Cargo compilation to two jobs, uses the dependency lock for
compiling recipes, and runs tests with two threads. The Linux REAPI platform
declares OS/architecture constraints only; executor properties come from the
external operator rc.

## Control flow

The implemented product path is:

```text
REW export -> typed O1/PEQ9 desired document -> snapshot/diff plans
           -> explicit apply -> complete readback -> explicit rollback

Logic AUv3 UI -> App Group socket -> foreground DCXLogicHelper
              -> exact bundled dcxctl -> RS-232 DCX2496
```

The AUv3 is a control-only MIDI FX with no audio input or audio DSP. It exposes
one stable stereo output bus required by the host's MIDI-processor lifecycle;
its render block passes MIDI through and performs no IPC, process launch,
filesystem access, or serial work. Project recall stages desired state only.
The foreground helper owns one single-flight child transaction and is the only
Apple process that can execute the bundled `dcxctl`. The separate CoreMIDI
Commands and Status endpoints have no device-control packet mapping in bridge
v2.

Bridge `dcx.logic-bridge/v2` carries either desired-profile generation and adds
the offline `feedback.notch.plan` operation, so the AU can list and stage static
O4 notch plans. See [`docs/logic-notch-surface.md`](docs/logic-notch-surface.md).

On a nonzero child exit, the helper returns a bounded `failureDiagnostic` with
the exit code, duration, stderr size/digest, and an allowlisted failure category.
The AU displays the category, including Search identity counts or the failed
Dump0/Dump1 stage. The classifier recognizes the exact Identity Search
`LiveSearchFailed` incomplete message and the snapshot error vocabulary, with
at most one `Capture(...)` envelope from mutation orchestration. Identity Search
incomplete counts describe the exhausted 20-attempt qualification loop; other
Identity Search failure phases remain unclassified. Raw stderr is neither
displayed nor saved. Unknown, oversized, nested, multiline, or changed error
formats remain unclassified. A cleanup-failure flag reports an
explicit failure; its absence is not independent proof of device restoration.
Launch and output-limit failures have separate fixed messages. An output-limit
failure leaves device state unverified. These errors do not automatically retry
the child or clear an admitted mutation's durable recovery state.
The native regression label is `//apple:child_failure_diagnostics` (PZM only).
Its fixtures are synthetic examples of source-emitted Rust error formats;
passing the test establishes classification behavior, not named-device proof.

## CLI

Discovery uses one open descriptor to collect ten validated Search identities,
with five-second pacing and at most ten empty-timeout replays:

```sh
dcxctl discovery live-search \
  --tty /dev/cu.usbserial-EXACT_DEVICE \
  --expected-device 0
```

A read-only level meter confirms one Search identity, then sends ten fixed
meter queries 500 ms apart and decodes each exact 25-byte reply. It writes no
remote mode and no parameter:

```sh
dcxctl discovery live-meter \
  --tty /dev/cu.usbserial-EXACT_DEVICE \
  --expected-device 0
```

A complete raw `SnapshotV1` contains one validated identity plus exact 1015-byte
Dump0 and 911-byte Dump1 frames and their canonical digests. Capture is not
query-only: it writes transmit remote mode (`3F 08`) before Dump0 and
receive-direct (`3F 04`) after Dump1:

```sh
dcxctl control snapshot \
  --tty /dev/cu.usbserial-EXACT_DEVICE \
  --expected-device 0 > snapshot.json
```

If an earlier interrupted session left the device transmitting unsolicited
direct-parameter traffic, recovery is a separate explicit state write. It
discards input without parsing it, writes exactly one typed ReceiveDirect
command, observes a bounded quiet window, restores the tty, and closes. Its
receipt proves write acceptance and observed quiet, not a device acknowledgement;
a normal complete snapshot must establish identity and state afterward.

```sh
dcxctl control recover-receive-direct \
  --tty /dev/cu.usbserial-EXACT_DEVICE \
  --expected-device 0
```

REW import and slot mapping are offline. The MVP writable mapping is exactly
physical output O1, PEQ9: channel 5 parameters `0x3b` through `0x3e`
(frequency, Q, gain, and filter kind). It deliberately excludes EQ enable,
editor selection, and shelf slope. One further reviewed direct address exists
outside the REW path: the O4 output mute (channel 8, parameter `0x03`, Dump1
byte 223), fixture-derived for Legalab's first-sound preparation and pending
hardware confirmation by the WORD-FS-A silent mute-frame rehearsal. The closed
MVP routing set (see "MVP routing" below) is reachable only through
`dcx.desired-routing/v1`.

```sh
dcxctl rew plan-slot fixtures/rew/SYNTHETIC-cut-only.txt \
  --target-output 1 --filter-index 1 --peq-slot 9

dcxctl control diff --snapshot snapshot.json --profile desired-profile.json \
  > transaction-plans.json
```

`desired-profile.json` is the strict `dcx.desired-profile/v1` bridge document;
its `document` value is the unchanged `rew plan-slot` result. `control diff`
derives the exact desired snapshot and inverse values from the immutable
baseline and emits zero or one exact O1/PEQ9 semantic change plus strict raw
`apply_plan` and `rollback_plan` carriers. Profile identity and revision are
1–128 ASCII bytes, and every digest is `sha256/` plus 64 lowercase hexadecimal
digits. The document is exactly O1, channel 5, PEQ9 with four ordered actions:
frequency (`0x3b`), Q (`0x3c`), cut-only gain (`0x3d`), and peak kind (`0x3e`).

The diff output is one envelope. Extract its two immutable carriers before a
live command:

```sh
jq -e '.apply_plan' transaction-plans.json > apply-plan.json
jq -e '.rollback_plan' transaction-plans.json > rollback-plan.json
```

Live mutation accepts only those carriers. Apply first captures and compares a
fresh complete baseline on the same descriptor; a stale plan is rejected before
the direct write. Apply and rollback then attempt complete readback. If that
capture is unavailable, the Apple bridge returns an omitted or null `readback`
or `restored` document with false equality and an explicit unresolved/rollback
state; it never fabricates a successful snapshot.

```sh
dcxctl control apply \
  --tty /dev/cu.usbserial-EXACT_DEVICE --expected-device 0 \
  --plan apply-plan.json

dcxctl control readback \
  --tty /dev/cu.usbserial-EXACT_DEVICE --expected-device 0

dcxctl control rollback \
  --tty /dev/cu.usbserial-EXACT_DEVICE --expected-device 0 \
  --plan rollback-plan.json
```

`dcxctl control verify-containment --plan apply-plan.json --readback
readback.json` is offline: it exits non-zero when any bit differs from the
plan's baseline outside the projected addresses (only the plan's own bits of a
shared 7-of-8 carrier byte) and the touched dump trailer.
`scripts/serial-probe.sh` runs it on every named-device O4 round trip.

Legalab owns the physical mute, route, authorization, and attended-stop
preconditions for every live invocation. This repository does not duplicate
those records.

### Static feedback suppression (O4 notches)

`dcxctl feedback` turns a ring-out frequency list or a REW Generic EQ export
into bounded cut-only notches on the O4 (PA) PEQ bank, placed only above the
operator's active bands. It is offline; the result is a strict
`dcx.desired-profile/v2` (O4 only) that goes through the same `control diff`, `apply`,
and `rollback` carriers. See
[`docs/feedback-suppression.md`](docs/feedback-suppression.md). The Logic AU
can run the same offline plan through the helper and stage the result; see
[`docs/logic-notch-surface.md`](docs/logic-notch-surface.md).

```sh
dcxctl feedback import --frequency-list ring-out.txt --target-output 4 > measurement.json
dcxctl feedback inspect --snapshot snapshot.json --target-output 4
dcxctl feedback plan --measurement measurement.json --snapshot snapshot.json > notch-plan.json
dcxctl feedback desired-profile --plan notch-plan.json \
  --profile-id o4-feedback --revision 2026-10-07 > desired-profile.json
dcxctl control diff --snapshot snapshot.json --profile desired-profile.json \
  > transaction-plans.json
```

### MVP routing (muted bench)

`dcxctl routing` binds the closed routing set admitted by
`dec-autonomous-muted-bench-20261007`: the O4/O5/O6 mutes, the O4 and O3
sources, and the setup input sum (off or A+B only). The result is a strict
`dcx.desired-routing/v1` that goes through the same `control diff`, `apply`,
and `rollback` carriers. Actions are written mutes first, then the input sum,
then the O4 and O3 sources; rollback is the exact reverse. Single-field
profiles serve one-at-a-time probes. `--o5-mute` and `--o6-mute` accept `on`
only: no apply or rollback carrier on any lane ever unmutes O5 or O6, so a
profile that mutes a live O5/O6 cannot be staged either.

```sh
dcxctl routing inspect --snapshot snapshot.json
dcxctl routing desired-profile --o5-mute on --profile-id probe-o5 \
  --revision 2026-10-08 > probe-o5.json
dcxctl routing desired-profile --mvp --profile-id mvp-routing \
  --revision 2026-10-08 > mvp-routing.json
dcxctl control diff --snapshot snapshot.json --profile mvp-routing.json \
  > transaction-plans.json
```

### Typed parameter writes

`dcxctl write` plans typed changes (PEQ band, PEQ on/off and band count,
crossover, output gain, mute, polarity, delay, limiter on O1-O4; input A-C
gain; an O3/O4 source behind two consents) into one reviewed frame bound to an
exact baseline, with an exact touched-address inverse. `write plan` is a dry
run that prints the exact frame bytes; `write verify` is the offline readback
check. O5/O6 are never addressed and every plan is refused while either reads
unmuted. `write apply|rollback` exist only behind the non-default
`typed-write-live` feature, which unattended builds never enable; Legalab
ruling `dec-dcx-attended-software-writes-20261019` admits attended software
writes only (at most 5 remote-mode writes per apply, 3 per rollback). See
[`docs/typed-writes.md`](docs/typed-writes.md).

```sh
dcxctl write show --snapshot snapshot.json
dcxctl write plan --snapshot snapshot.json --plan changes.json > tx.json
dcxctl write verify --plan apply-plan.json --readback readback.json
```

### Channel controls

Run `dcxctl profile capabilities` to list the reviewed controls on every DCX
input and output. Add `--lane O4` for the shared vocal bus or `--lane C` for
its input. The AU **Channel controls** menu reads the same catalog offline.
The output lists crossover links with the evidence for each direction.
A capability describes the protocol layout. Use a captured snapshot to
inspect the current state and review a plan before changing it.

In the AU, **Inspect channel EQ** takes one snapshot. Switch outputs within
the view to inspect the same capture. The curve sums enabled bell and shelf
filters. A bypassed bank shows a flat line. Invalid bank codes suppress the
curve on that output. Crossover, delay and limiter settings appear below it.
Agents can read the same snapshot projection with
`dcxctl write show --eq-curves --snapshot snapshot.json`.

Select a band in **Inspect channel EQ** to propose frequency, gain, Q and
shelf changes. **Activate band** can enable the bank or include its next free
slot. **Preview proposal** compares the captured and proposed curves.
**Copy proposal** exports the exact snapshot-bound request. To reproduce the
diff, run `dcxctl write eq-preview --snapshot snapshot.json --proposal proposal.json`.
An admitted plan includes the ordinary typed write document. Reserved outputs
and policy refusals carry a curve and the reason the planner withheld a plan.
For a qualified O4 proposal, **Open O4 audition** rechecks the captured digest
and opens the bounded O4 editor with the proposed values.

### Output profile chains

`dcxctl profile plan` takes a Legalab `DcxOutputProfileV1`
(`legalab.dcx-output-profile/v1`, one output's typed state with exact codes)
and a snapshot, and plans the ordered chain of `write apply` transactions
that moves that output's PEQ, gain and crossover to the profile: each step
one frame, at most a 3 dB summed rise above 0 dB (a cut lifted toward flat
is free), output gain at most +3 dB, cut-only, a cut band retuned only from
0 dB, at most 8 active bands, each with its predicted
digest and exact rollback. Mute, source, polarity, delay and limiter are
verify-only. `profile verify` is the offline gate; `profile apply` exists
only behind `typed-write-live` (Legalab `dec-scene-dcx-apply-20261021`). See
[`docs/typed-writes.md`](docs/typed-writes.md#output-profile-chains).

```sh
dcxctl profile plan --profile dcx-o4-vocal.json --snapshot snapshot.json > chain.json
dcxctl profile verify --profile dcx-o4-vocal.json --snapshot readback.json
```

## Serial boundary

- The caller supplies one exact `/dev/cu.usbserial-*` callout; the program never
  enumerates ports.
- The tty opens nonblocking with `O_NOCTTY` and `TIOCEXCL`, snapshots termios and
  modem lines, configures 38400 8N1 once, and reuses the descriptor.
- Every request is a closed typed value. Dump capture and readback send the
  named-device-qualified transmit-only remote mode before Dump0/Dump1, then
  make one source-documented receive-only transition. Once a transmit-capable
  mode is attempted, consuming finish performs that same bounded receive-only
  quiescence on every later failure before restoring the tty. Apply and rollback
  use receive-and-transmit only immediately before the reviewed direct command.
  No unobserved disable frame is invented.
- A session open drains stale input until one bounded quiet window passes,
  before any write. After that, queued input blocks a write. Reads have exact
  response ceilings and stop on timeout, malformed framing, wrong address/part,
  overflow, or EOF.
- The separate `recover-receive-direct` operation is the only write path that
  proceeds past queued input: it discards rather than accepts pending input and
  can write only the closed, named-device ReceiveDirect command at fixed 38400. It
  drains resumed input without parsing until one continuous bounded quiet
  window is observed; it never retries the typed write.
- Finish restores and reads back the original terminal and modem-line state,
  then closes. Raw paths and response payloads stay out of diagnostics.

## Build and validation

```sh
nix develop
just check
just bazel-check
just live-package
just apple-package-check
just apple-bundle-check
just apple-adhoc-bundle
just apple-team-signed-bundle
just product-check
```

Bazel exposes `//:dcxctl` and the macOS-only `//:dcxctl_live_control`; the old
`//:dcxctl_live_discovery` label aliases the latter. Injected Rust tests never
open a device. `//:apple_bundle_sources` and `//:dcx_logic_bridge_schema` make
the native Apple and bridge-schema inputs traversable without duplicating the
XcodeGen build in Bazel. XcodeGen is the checked-in Apple project source;
generated projects and build products are ignored. `just check` stays on the
portable Rust path; `just product-check` adds schema validation and the unsigned
arm64 Apple bundle build.

The Swift package and unsigned arm64 helper/AUv3 bundle compile locally. That is
build evidence only: signed PZM artifacts, `auval`, Logic discovery/insertion,
named-device snapshot, live apply/readback/rollback, and audio flow remain
separate runtime qualifications until their receipts exist.

`just apple-adhoc-bundle` builds the Release carrier unsigned, then signs the
bundled `dcxctl`, AUv3, and containing app from the inside out with ad-hoc
signatures. It verifies arm64 binaries, signatures, entitlement separation,
bundle/component identifiers, and the absence of provisioning profiles. This is
the bounded carrier for helper-absent AU discovery and `auval`; because an ad-hoc
signature has no team identifier, the carrier uses qualification-only app and AU
entitlements that omit the production App Group and serial access. It does not
qualify App Group access, helper IPC, installation, registration, Logic, or
device behavior.

`just apple-team-signed-bundle` builds Release unsigned and then manually signs
the bundled `dcxctl`, AUv3, and containing app from the inside out with one exact
Apple Development or Developer ID Application identity from team
`QP994XQKNH`. It uses the production entitlement split, including the
team-prefixed macOS App Group `QP994XQKNH.io.tinyland.dcx2496` and helper-only
serial access, while requiring that the app and extension contain no
provisioning profiles. Exactly one valid same-team identity must be visible by
default. Set `DCX_CODESIGN_IDENTITY` to one exact certificate SHA-1 or full
identity label to select among multiple valid identities; set
`DCX_CODESIGN_KEYCHAIN` to bind discovery and signing to one host-owned
temporary keychain. A noninteractive caller can additionally set
`DCX_CODESIGN_KEYCHAIN_PASSWORD_FILE` to a caller-owned password file; the
recipe uses it only to unlock that selected keychain before discovery and again
after the unsigned archive, immediately before signing. The recipe verifies
arm64 binaries, nested signatures, the exact team and selected leaf authority,
exact entitlements, and `aumi/DcxC/TnLd` metadata. It never imports the signing
credential and does not install or register the app, launch a GUI, or run
`auval`.

New work is licensed under either Apache-2.0 or MIT, at your option. See
`NOTICE`, `LICENSE`, and `LICENSE-APACHE`.
