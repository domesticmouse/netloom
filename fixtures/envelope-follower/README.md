# Envelope Follower with Skew Limiter — Full 80-Component Benchmark Fixture

Canonical 80-Component North-Star acceptance benchmark for Netloom Phase 4 (Issue #17, `docs/spec.md` §1.2 and §8), captured end-to-end through the Netloom + AGY workflow against [`domesticmouse/EnvelopeFollower`](https://github.com/domesticmouse/EnvelopeFollower) / [`domesticmouse/EnvelopeFollowerWithSkewLimiter`](https://github.com/domesticmouse/EnvelopeFollowerWithSkewLimiter).

## Files

- `envelope_follower.circuit.yaml` — Canonical layout-free **Circuit** (ADR-0001 / ADR-0002 / ADR-0003).
- `envelope_follower.symbols.kicad_sym` — Flattened KiCad 10 **Symbol Definition** lockfile (13 stock symbols, zero `(extends ...)`), enabling 100% offline opening, **ERC**, and export without KiCad installed.
- `golden/envelope_follower.net` — Netloom deterministic KiCad 10 version E `.net` output.
- `golden/envelope_follower_jlcpcb_bom.csv` — Netloom 4-column JLCPCB PCBA BOM CSV output.
- `reference/envelope_follower.net` — Ground-truth reference `.net` from `domesticmouse/EnvelopeFollowerWithSkewLimiter`.
- `reference/jlcpcb_bom.csv` — Ground-truth reference 4-column JLCPCB PCBA BOM CSV from `domesticmouse/EnvelopeFollowerWithSkewLimiter`.

## Manifest Summary

- **Blocks (8):** `power_supply`, `input_preamp`, `precision_fwr`, `slew_input_and_limiter`, `smooth_filter`, `output_summer_and_offset`, `led_driver`, `test_points`
- **Components (80) / Units (88) / Symbols (13):**
  - **Multi-unit ICs (2):** `U1` and `U2` (`Amplifier_Operational:TL074`, flattened from `LM2902`, `TL074HIDR` / `C2878713`) with 10/10 **Units** utilized across 6 **Blocks** (`U1.1` → `input_preamp`, `U1.2`/`U1.3` → `precision_fwr`, `U1.4`/`U2.1` → `slew_input_and_limiter`, `U2.2`/`U2.3` → `output_summer_and_offset`, `U2.4` → `led_driver`, `U1.5`/`U2.5` → `power_supply`).
  - **Assembly Buckets:**
    - `basic_smd` (33 placements across 14 LCSC SKUs)
    - `extended_smd` (17 placements across 3 LCSC SKUs: `TL074HIDR` `C2878713`, `BAT54S` `C83935`, `10k 0.1%` `C95204`)
    - `manual_tht` (18 parts: `J_PWR`, `C1`, `C2`, `J1`, `RV1`, `C7`, `J2`, `RV2`, `RV3`, `C11`, `C12`, `C13`, `SW2`, `SW1`, `RV4`, `J3`, `J4`, `LED1`)
    - `dnp` (12 test points: `TP1`–`TP12`, LCSC `C5199801`)
- **Nets (48):** 3 externally driven **Power Rails** (`+12V`, `-12V`, `GND`) + 45 power-protection and signal **Nets**.
- **Explicit No-Connects (4):** `SW1.1`, `SW2.1`, `J3.TN`, `J4.TN`.
- **JLCPCB PCBA BOM:** 17 unique SMD rows covering 50 placements, achieving 100% parity with `reference/jlcpcb_bom.csv` while strictly excluding all 18 Manual THT and 12 DNP components.

## Verification

Run the Phase 4 verification gate:

```bash
./scripts/phase4_envelope_follower_gate.sh
```

Or run the CLI/MCP and GUI verification gates directly:

```bash
cargo test -p netloom-cli --test phase4_envelope_follower_gate --locked
cargo test -p netloom-gui --test phase4_envelope_follower_gui_gate --locked
```
