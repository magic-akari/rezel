use rezel_common::{NodeFlags, NodeSet, NodeType, TextSize, Tree, TreeChild};
use rezel_highlight::{TagSet, get_style_tags, style_tags, tags};

#[test]
fn combines_sources_by_context_depth_then_source_order() {
    let tags = tags();
    let general = style_tags([("Name", tags.variable_name)]).unwrap();
    let specific = style_tags([("Root/Name", tags.type_name)]).unwrap();
    let override_rule = style_tags([("Root/Name", tags.property_name)]).unwrap();
    let nodes = NodeSet::new(vec![
        NodeType::new(0, "Root", NodeFlags::TOP),
        NodeType::new(1, "Name", NodeFlags::default()),
    ]);
    let length = TextSize::from(1);

    for sources in [
        [general.clone(), specific.clone(), override_rule.clone()],
        [specific, override_rule, general],
    ] {
        let nodes = nodes.extend(&sources);
        let name = Tree::new(nodes.types()[1].clone(), vec![], vec![], length);
        let tree = Tree::new(
            nodes.types()[0].clone(),
            vec![TreeChild::Tree(name)],
            vec![TextSize::from(0)],
            length,
        );
        let style = get_style_tags(&tree.top_node().first_child().unwrap()).unwrap();
        assert_eq!(style.tags(), &TagSet::from(tags.property_name));
    }
}
