# Shared word-list merge examples

Both Blood programs check the stored records against the examples here.
Each file contains `inputs` (one `words.json` per computer) and `merged`
(the records expected in every arrival order). The first input supplies the
device ID. Compare records without relying on whitespace or key order.

The [desktop examples](../crates/thalvi-desktop/tests/fixtures/words/) also
give the lists users should see. Blood saves and reloads the intermediate
result after each merge. Two IDs can represent the same visible entry.
Keeping both lets one survive a deletion on a computer that knew only the other.
