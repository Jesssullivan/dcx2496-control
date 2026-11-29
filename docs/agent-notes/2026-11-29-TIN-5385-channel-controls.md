# DCX channel controls

Jess requested per-lane DSP discovery for the AU and agent API under TIN-5385.
The Rust catalog projects each lane from `layout::reviewed_address` and the
linked frequencies from `layout::LINKED_CROSSOVERS`. Its read-only CLI lives
at `dcxctl profile capabilities`. The AU menu reads the generated resource.
The parity test compares the resource against the complete Rust projection.

This catalog describes reviewed protocol fields. The O4 bus shares its
processing across every routed source. Input C exposes gain. Dynamic EQ
and compressor settings still lack reviewed addresses. A named-device
capture and plan remain necessary to assess the current setting, linked
effects and admission for a specific edit.
