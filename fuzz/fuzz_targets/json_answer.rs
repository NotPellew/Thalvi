//! A speech server's JSON answer into both readers; a text they find is the one `serde_json` finds
//! when it reads the whole answer.
#![no_main]

use libfuzzer_sys::fuzz_target;
use serde_json::Value;
use thalvi_desktop::secondary::answer;

fuzz_target!(|data: &[u8]| {
    let whole = serde_json::from_slice::<Value>(data).ok();
    for (read, at) in [
        (answer::transcription(data), "/text"),
        (answer::chat(data), "/choices/0/message/content"),
    ] {
        if let (Ok(read), Some(whole)) = (read, &whole) {
            let text = whole.pointer(at).and_then(Value::as_str);
            assert_eq!(Some(read.text.as_str()), text, "{at}");
        }
    }
});
