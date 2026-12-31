// A store of format 1, whose log holds every kind of event, every field and every value of that format, made up. The
// owner has such a store, so the sample does not change. `state.txt` is what the fold makes of it. It is written anew
// only where the state gains a field that this log fills, or loses or renames one: another value in it is another
// transition of the fold, and so another format too.

mod sample;

use sample::{FORMAT_1, assert_held, assert_kept, told};

#[test]
fn the_sample_is_read_folded_and_written_back_as_it_stands() {
    assert_kept("format-1", FORMAT_1);
    assert_held("format-1", &told(FORMAT_1), include_str!("state.txt"));
}
