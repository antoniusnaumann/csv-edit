# csv-edit

A terminal editor for CSV and TSV with Vim-style keys.

```sh
cargo install --path .
csv data.csv
```

| Keys | Action |
| --- | --- |
| `hjkl` or arrows, with Shift to jump | Move |
| `gg`, `gr 12`, `gc AA`, `R` / `C` | Go to A1, a row, a column, or the next filled cell |
| `i` / `c`, then Enter or Esc | Edit or clear and edit. Ctrl+C cancels. |
| `ar/ac`, `Ar/Ac`, `dr/dc` | Add after, add before, or delete a row/column |
| `Ctrl+h` then `r/c/h` | Hide a row, a column, or all blank rows and columns |
| `Ctrl+Shift+h` then `r/c/h` | Unhide the next row/column or unhide all |
| `u/U`, `y/p` | Undo/redo, copy/paste via the macOS clipboard |
| `:x` / `:wa`, `:q`, `:q!` | Save and exit, quit, or discard and quit |

Run `csv --help` for all shortcuts and delimiter options.
