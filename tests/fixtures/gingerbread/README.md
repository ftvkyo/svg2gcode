# gingerbread

Gear-shaped art board, the example of [wntrblm/Gingerbread.py](https://github.com/wntrblm/Gingerbread.py): one large copper polygon on the front, an outline with four inner cutouts.

## Provenance

- Upstream commit: `a86c71e47ac71070753b21bb5dc2d518f216420c`
- Board file: `example/example.kicad_pcb`, written by Gingerbread rather than KiCad (`generator "Gingerbread"`, format `20211014`, i.e. KiCad 6.0)
- SVGs: exported with KiCad 10.0.8 kicad-cli, then renamed (their `<title>` still carries the original name):

```
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers F.Cu -o gingerbread-F_Cu.svg example/example.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 0 --layers Edge.Cuts -o gingerbread-Edge_Cuts.svg example/example.kicad_pcb
kicad-cli pcb export svg --mode-single --exclude-drawing-sheet --black-and-white --check-zones --drill-shape-opt 2 --layers Edge.Cuts -o gingerbread-Holes.svg example/example.kicad_pcb
```

- B.Cu is empty, so there is no `B_Cu` export
- `Holes` adds one r=3.045 mounting hole, bored with a 3.2 mm bit because boring needs a bit of at least half the hole's radius

## Licence

[MIT](LICENSE), Copyright (c) 2021 Alethea Katherine Flowers.
The SVGs are plotted from the upstream board file without changes to the design.

## Summary

`summary.txt` is what `cargo test` expects each job's G-code to do, see `../cryptodancer/README.md`.
The G-code and the overview SVG of the last run are in `tmp/test-output/fixture-gingerbread/`.
