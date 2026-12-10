#![cfg(feature = "highlight")]

use rezel_common::TextSize;
use rezel_highlight::tags;
use rezel_lang_java::HighlightSpan;

fn highlights(source: &str) -> Vec<HighlightSpan> {
    let tree = rezel_lang_java::parser()
        .with_strict(true)
        .parse(source)
        .unwrap();
    let mut spans = Vec::new();
    rezel_lang_java::highlight_spans(&tree, None, |span| spans.push(span));
    spans
}

#[test]
fn highlights_declaration_and_type_use_annotation_names() {
    let source = "@Simple @pkg.Outer.Mark class T { String @nested.Ann(1) [] values; }";
    let spans = highlights(source);
    let annotation = tags().annotation;

    for name in ["Simple", "pkg.Outer.Mark", "nested.Ann"] {
        let from = source.find(name).unwrap();
        for byte in from..from + name.len() {
            let position = TextSize::try_from(byte).unwrap();
            assert!(
                spans.iter().any(|span| {
                    span.range.contains(position) && span.tags.as_slice().contains(&annotation)
                }),
                "annotation {name:?} at byte {byte} is missing its tag"
            );
        }
    }
}

#[test]
fn highlights_non_sealed_as_one_modifier() {
    let source = "sealed class Parent permits Child {} non-sealed class Child extends Parent {}";
    let spans = highlights(source);
    let modifier = tags().modifier;
    let modifiers: Vec<_> = spans
        .iter()
        .filter(|span| span.tags.as_slice() == [modifier])
        .map(|span| &source[usize::from(span.range.start())..usize::from(span.range.end())])
        .collect();
    assert_eq!(modifiers, ["sealed", "permits", "non-sealed"]);
}
