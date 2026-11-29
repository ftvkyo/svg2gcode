# flower

PCB art flower from [pdp7/art](https://github.com/pdp7/art): a 441-segment outline, arc tracks on the back, copper text and a zone on the front.

## Provenance

- Upstream commit: `9590ce4bc7130aa0c8fb8163897e883b6141e322`
- Board file: `flower-v3.kicad_pcb`, a KiCad 6.0 development build (`generator pcbnew`, format `20210126`, no `generator_version`)
- SVGs: exported with KiCad 10.0.8 kicad-cli, then renamed (their `<title>` still carries the original name):

```
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers B.Cu -o flower-B_Cu.svg flower-v3.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers F.Cu -o flower-F_Cu.svg flower-v3.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers Edge.Cuts -o flower-Edge_Cuts.svg flower-v3.kicad_pcb
```

- All pads are SMD, so there is no `Holes` export; the two vias are not drill marks anyway, so they are drilled from their annular rings in `B_Cu`
- `Edge_Cuts` has a stray r=0.05 dot, which the cut and the tour leave alone

## Licence

[Apache-2.0](LICENSE), by [pdp7](https://github.com/pdp7) (the licence names no copyright holder).
The SVGs are plotted from the upstream board file without changes to the design.

## Summary

`summary.txt` is what `cargo test` expects each job's G-code to do, see `../cryptodancer/README.md`.
The G-code and the overview SVG of the last run are in `tmp/test-output/fixture-flower/`.
