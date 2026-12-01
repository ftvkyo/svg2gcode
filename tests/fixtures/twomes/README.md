# twomes

Twomes OpenTherm monitor from [energietransitie/twomes-opentherm-monitor-hardware](https://github.com/energietransitie/twomes-opentherm-monitor-hardware), a two-sided board with zones on both sides.

## Provenance

- Upstream commit: `b0f87e0f4ba66458a2dd19d6dc1b75e32669cd38`
- Board file: `pcb/OpenThermMonitorTwomes.kicad_pcb`, KiCad 5.1.9 (`host pcbnew "(5.1.9)-1"`, format `20171130`)
- SVGs and the drill file: exported with KiCad 10.0.8 kicad-cli, then renamed (the SVGs' `<title>` still carries the original name):

```
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers B.Cu -o twomes-B_Cu.svg pcb/OpenThermMonitorTwomes.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers F.Cu -o twomes-F_Cu.svg pcb/OpenThermMonitorTwomes.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers Edge.Cuts -o twomes-Edge_Cuts.svg pcb/OpenThermMonitorTwomes.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 2 --layers Edge.Cuts -o twomes-Holes.svg pcb/OpenThermMonitorTwomes.kicad_pcb
kicad-cli pcb export drill --drill-origin absolute -o . pcb/OpenThermMonitorTwomes.kicad_pcb
```

- `Holes` is Edge.Cuts with drill marks of the pads, each a plain black circle; the 14 vias are not among them
- `twomes.drl` is Excellon with every hole, vias included; the drill job takes it, and a test checks that it has every hole of `Holes`

## Licence

[CERN-OHL-P-2.0](LICENSE), Copyright 2022 [Research group Energy Transition, Windesheim University of Applied Sciences](https://windesheim.nl/energietransitie).
The SVGs and the drill file are exported from the upstream board file without changes to the design.

## Summary

`summary.txt` is what `cargo test` expects each job's G-code to do, see `../cryptodancer/README.md`.
The G-code and the overview SVGs of both sides from the last run are in `tmp/test-output/fixture-twomes/`.
