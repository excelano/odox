//! A slide's builds: what each click in a show reveals or takes away.

// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use odox_core::doc::{Presentation, Steps, Target};

fn deck() -> Presentation {
    let bytes = std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../corpus/libreoffice/builds.odp"),
    )
    .expect("the fixture");
    Presentation::read(&bytes).expect("it reads")
}

/// The index among the first page's children of the shape named `name`.
fn shape(deck: &Presentation, name: &str) -> usize {
    shape_on(deck, 0, name)
}

fn shape_on(deck: &Presentation, slide: usize, name: &str) -> usize {
    deck.slides()[slide]
        .shapes_indexed()
        .find(|(_, shape)| shape.attr(&odox_core::Ns::Draw, "name") == Some(name))
        .map(|(index, _)| index)
        .expect("the shape")
}

fn steps(deck: &Presentation, slide: usize) -> Steps {
    Steps::read(deck.slides()[slide].element)
}

#[test]
fn shape_hidden_until_its_click() {
    let deck = deck();
    let steps = steps(&deck, 0);
    let appears = Target::Shape(shape(&deck, "Appears"));
    assert!(!steps.visible(0, appears));
    assert!(steps.visible(1, appears));
    assert!(steps.visible(steps.len(), appears));
}

#[test]
fn paragraphs_appear_one_per_click() {
    let deck = deck();
    let steps = steps(&deck, 0);
    let points = shape(&deck, "Points");
    assert!(steps.visible(0, Target::Shape(points)));
    for (step, shown) in [(1, 0), (2, 1), (3, 2), (4, 3)] {
        for paragraph in 0..3 {
            assert_eq!(
                steps.visible(step, Target::Paragraph(points, paragraph)),
                paragraph < shown,
                "step {step}, paragraph {paragraph}"
            );
        }
    }
    assert_eq!(steps.veiled(1, points), vec![0, 1, 2]);
    assert_eq!(steps.veiled(3, points), vec![2]);
}

#[test]
fn exit_effect_hides_after_click() {
    let deck = deck();
    let steps = steps(&deck, 0);
    let leaves = Target::Shape(shape(&deck, "Leaves"));
    assert_eq!(steps.len(), 5);
    assert!(steps.visible(0, leaves));
    assert!(steps.visible(4, leaves));
    assert!(!steps.visible(5, leaves));
}

#[test]
fn with_previous_joins_step() {
    let deck = deck();
    let steps = steps(&deck, 0);
    let with = Target::Shape(shape(&deck, "WithFirst"));
    assert!(!steps.visible(0, with));
    assert!(steps.visible(1, with));
}

#[test]
fn after_previous_joins_step() {
    let deck = deck();
    let steps = steps(&deck, 0);
    let after = Target::Shape(shape(&deck, "AfterFirst"));
    assert!(!steps.visible(0, after));
    assert!(steps.visible(1, after));
}

#[test]
fn slide_without_timing_has_zero_steps() {
    let deck = deck();
    let steps = steps(&deck, 1);
    assert_eq!(steps.len(), 0);
    let plain = deck.slides()[1].shapes_indexed().next().expect("a shape").0;
    assert!(steps.visible(0, Target::Shape(plain)));
}

#[test]
fn an_effect_before_any_click_is_done_when_the_slide_opens() {
    let deck = deck();
    let steps = steps(&deck, 3);
    let opens = Target::Shape(shape_on(&deck, 3, "Opens"));
    assert_eq!(steps.len(), 3);
    assert!(steps.visible(0, opens));
}

#[test]
fn a_fade_out_hides_after_its_click() {
    let deck = deck();
    let steps = steps(&deck, 3);
    let fades = Target::Shape(shape_on(&deck, 3, "Fades"));
    assert!(steps.visible(2, fades));
    assert!(!steps.visible(3, fades));
}

#[test]
fn an_outline_builds_by_paragraph_with_its_sub_points() {
    let deck = deck();
    let steps = steps(&deck, 3);
    let outline = shape_on(&deck, 3, "Outline");
    let slides = deck.slides();
    let (_, placeholder) = slides[3]
        .shapes_indexed()
        .find(|(index, _)| *index == outline)
        .expect("the shape");
    assert_eq!(
        placeholder.attr(&odox_core::Ns::Presentation, "class"),
        Some("outline")
    );
    assert_eq!(steps.veiled(0, outline), vec![0, 1, 2]);
    assert_eq!(steps.veiled(1, outline), vec![2]);
    assert!(steps.veiled(2, outline).is_empty());
}

#[test]
fn a_text_only_effect_leaves_the_shape_and_veils_its_paragraphs() {
    let deck = deck();
    let steps = steps(&deck, 2);
    let index = shape_on(&deck, 2, "TextOnly");
    assert!(steps.visible(0, Target::Shape(index)));
    assert_eq!(steps.veiled(0, index), vec![0, 1]);
    assert!(steps.veiled(1, index).is_empty());
}

#[test]
fn a_paragraph_in_a_group_is_not_a_target() {
    let deck = deck();
    let steps = steps(&deck, 2);
    let group = deck.slides()[2]
        .shapes_indexed()
        .find(|(_, shape)| shape.is(&odox_core::Ns::Draw, "g"))
        .map(|(index, _)| index)
        .expect("the group");
    assert_eq!(steps.len(), 2);
    assert!(steps.veiled(0, group).is_empty());
}

#[test]
fn a_group_named_whole_is_a_target() {
    let mut deck = deck();
    let position = deck.slides()[2].position;
    let page = deck.page_mut(position).expect("the page");
    let group = page
        .elements_indexed()
        .find(|(_, e)| e.is(&odox_core::Ns::Draw, "g"))
        .map(|(index, _)| index)
        .expect("the group");
    if let Some(odox_core::Node::Element(g)) = page.children.get_mut(group) {
        g.set_attr(
            odox_core::xml::Name::new("draw", "id", odox_core::Ns::Draw),
            "whole",
        );
    }
    let mut stack = vec![&mut *page];
    while let Some(element) = stack.pop() {
        if element.attr(&odox_core::Ns::Smil, "targetElement") == Some("id9") {
            element
                .attrs
                .retain(|a| a.name.local.as_ref() != "sub-item");
            for attribute in &mut element.attrs {
                if attribute.name.local.as_ref() == "targetElement" {
                    attribute.value = "whole".to_owned();
                }
            }
        }
        for child in &mut element.children {
            if let odox_core::Node::Element(child) = child {
                stack.push(child);
            }
        }
    }
    let steps = steps(&deck, 2);
    assert!(!steps.visible(1, Target::Shape(group)));
    assert!(steps.visible(2, Target::Shape(group)));
}
