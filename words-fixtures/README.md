# Shared word-list merge examples

Each `*.json` file is one merge example used by Blood's tests and by Thalvi's
Rust tests. It holds:

- `inputs`: whole `words.json` files from different computers.
- `merged`: the records every order of merging those files must give.

Compare results semantically: `version` and `records` (in any order; keys and
whitespace may differ) and `device` equal to the first input's `device` when
that input is the base. A duplicate live record that loses becomes deleted with
its own `changed` plus 1; deletions keep their fields.
