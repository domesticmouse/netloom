# Envelope Follower U1 Front-End Slice Benchmark Fixture

Canonical 35-Component benchmark fixture for Netloom Phase 1–4 verification gates, derived from the `U1` front-end slice of [`domesticmouse/EnvelopeFollowerWithSkewLimiter`](https://github.com/domesticmouse/EnvelopeFollowerWithSkewLimiter).

## Files

- `envelope_follower_u1.circuit.yaml` — Canonical layout-free **Circuit** (ADR-0001 / ADR-0002 / ADR-0003).
- `envelope_follower_u1.symbols.kicad_sym` — Flattened KiCad 10 **Symbol Definition** lockfile (10 symbols, zero `(extends ...)`), enabling 100% offline opening, **ERC**, and export without KiCad installed.
- `golden/envelope_follower_u1.net` — Netloom deterministic KiCad 10 version E `.net` output.
- `golden/envelope_follower_u1_jlcpcb_bom.csv` — Netloom 4-column JLCPCB PCBA BOM CSV output.

## Manifest Summary

- **Blocks (5):** `power_supply`, `input_preamp`, `precision_fwr`, `rect_output`, `test_points`
- **Components (35) / Units (39) / Pins (89: 88 connected, 1 No-Connect):**
  - **Multi-unit IC:** `U1` (`Amplifier_Operational:TL074`, flattened from `LM2902`, `TL074HIDR` / `C2878713`) with 5/5 **Units** distributed across 4 **Blocks** (`U1.1` → `input_preamp`, `U1.2` & `U1.3` → `precision_fwr`, `U1.4` → `rect_output`, `U1.5` → `power_supply`).
  - **Assembly Buckets:** 11 `basic_smd`, 12 `extended_smd`, 7 `manual_tht` (`J_PWR`, `C1`, `C2`, `J1`, `RV1`, `C7`, `J2`), 5 `dnp` (`TP1`–`TP5`).
- **Nets (23):** 3 externally driven **Power Rails** (`+12V`, `-12V`, `GND`) + 20 power-protection and signal **Nets**.
- **Explicit No-Connect (1):** `J2.TN` (contrasted with `J1.TN`, normalled to `GND`).

## Verification & Regeneration

Run the headless CLI verification gate:

```bash
cargo test -p netloom-cli --test envelope_follower_u1_gate
```

Regenerate the fixture files from scratch via `netloom symbol refresh` and `netloom batch`:

```bash
cargo test -p netloom-cli --test envelope_follower_u1_gate regenerate_committed_envelope_follower_u1_fixture -- --ignored
```
