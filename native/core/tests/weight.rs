//! A small file must not take gigabytes of memory while it is read.

use visual_manager_core::document::{self, DocumentError};

fn parse(rest: &str) -> Result<(), DocumentError> {
    let id = "0".repeat(32);
    let text = format!(
        r#"{{"format":"visual-manager-workspace","version":1,"id":"{id}","paths":"unix","next_key":10,"next_slot":0,{rest}}}"#
    );
    document::parse(text.as_bytes()).map(drop)
}

/// Each map takes 7 bytes here and about 900 in memory.
fn maps(count: usize) -> String {
    format!("[{}{{}}]", r#"{"":0},"#.repeat(count))
}

#[test]
fn values_that_grow_in_memory_are_refused_wherever_they_are() {
    let (few, many) = (maps(10), maps(700_000));
    for place in [
        r#""assets":[],"objects":[],"new":MAPS"#,
        r#""assets":[],"objects":[],"new":{"a":[MAPS]}"#,
        r#""assets":[],"objects":[],"view":{"x":0,"y":0,"zoom":1,"new":MAPS}"#,
        r#""assets":[],"objects":[],"root":{"path":"/a","scan":true,"new":MAPS}"#,
        r#""assets":[{"id":1,"path":"/a","new":MAPS}],"objects":[]"#,
    ] {
        parse(&place.replace("MAPS", &few)).unwrap();
        let result = parse(&place.replace("MAPS", &many));
        assert!(matches!(result, Err(DocumentError::TooLarge)), "{place}");
    }
    // These cannot be read either way, but the attempt keeps them all for a moment.
    for place in [
        r#""assets":[],"objects":[],"volumes":[MAPS]"#,
        r#""assets":[],"objects":[],"volumes":[{"bytes":MAPS}]"#,
        r#""assets":[],"objects":[],"volumes":[{"bytes":"","new":MAPS}]"#,
        r#""assets":[],"objects":[],"root":{"path":MAPS,"scan":true}"#,
        r#""assets":[],"objects":[],"root":{"path":"/a","relative":MAPS,"scan":true}"#,
        r#""assets":[{"id":1,"path":MAPS}],"objects":[]"#,
    ] {
        let result = parse(&place.replace("MAPS", &many));
        assert!(matches!(result, Err(DocumentError::TooLarge)), "{place}");
    }
}

#[test]
fn paths_that_are_not_text_weigh_nothing() {
    let asset = |id| format!(r#"{{"id":{id},"path":{{"bytes":"2f61{id:08x}"}}}}"#);
    let assets: Vec<_> = (1..700_000).map(asset).collect();
    let rest = format!(r#""assets":[{}],"objects":[]"#, assets.join(","));
    let result = parse(&rest);
    // Only their keys are beyond `next_key`.
    assert!(!matches!(result, Ok(()) | Err(DocumentError::TooLarge)));
}
