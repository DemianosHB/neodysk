#![no_main]

use libfuzzer_sys::fuzz_target;

use infinidysk_indexer::xml::{Element, parse};

fn walk(element: &Element, depth: usize) {
    if depth > 64 {
        return;
    }
    let _ = (
        element.local.as_str(),
        element.attr("type"),
        element.child_text_ci("title"),
    );
    let _ = element.newznab_attrs().count();
    for child in &element.children {
        walk(child, depth + 1);
    }
}

fuzz_target!(|data: &[u8]| {
    if let Ok(root) = parse(data) {
        walk(&root, 0);
    }
});
