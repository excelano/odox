//! Hyperlinks made, changed and taken off.

// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use odox_core::edit::{Refused, followable, make_link, remove_link, set_link, text};
use odox_core::{Element, Ns, xml};

const NAMESPACES: &str = r#"xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:xlink="http://www.w3.org/1999/xlink""#;

fn content(body: &str) -> Element {
    let source = format!(
        "<office:document-content {NAMESPACES}><office:body><office:text>{body}</office:text></office:body></office:document-content>"
    );
    xml::parse(source.as_bytes(), "test").expect("a content root")
}

fn written(root: &Element) -> String {
    let body = root.at(&[0, 0]).expect("the text");
    String::from_utf8(xml::serialize(body)).expect("UTF-8")
}

const FIRST: [usize; 3] = [0, 0, 0];

#[test]
fn link_wraps_range_across_spans() {
    let mut root = content(
        r#"<text:p>Read <text:span text:style-name="B">the bold</text:span> news</text:p>"#,
    );
    let link =
        make_link(&mut root, (&FIRST, 9), (&FIRST, 17), "https://example.com").expect("made");
    let out = written(&root);
    assert!(
        out.contains(r#"<text:span text:style-name="B">the </text:span><text:a xlink:type="simple" xlink:href="https://example.com"><text:span text:style-name="B">bold</text:span> new</text:a>s"#),
        "{out}"
    );
    assert_eq!(
        text(root.at(&FIRST).expect("paragraph")),
        "Read the bold news"
    );
    assert!(root.at(&link).is_some_and(|a| a.is(&Ns::Text, "a")));
}

#[test]
fn edit_changes_href_and_text() {
    let mut root = content(
        r#"<text:p>See <text:a xlink:type="simple" xlink:href="https://a.example">here</text:a>.</text:p>"#,
    );
    set_link(&mut root, &[0, 0, 0, 1], "https://b.example", "there").expect("set");
    let out = written(&root);
    assert!(
        out.contains(
            r#"<text:a xlink:type="simple" xlink:href="https://b.example">there</text:a>."#
        ),
        "{out}"
    );
}

#[test]
fn edit_keeps_formatting_when_the_text_stays() {
    let mut root = content(
        r#"<text:p><text:a xlink:type="simple" xlink:href="https://a.example"><text:span text:style-name="B">here</text:span></text:a></text:p>"#,
    );
    set_link(&mut root, &[0, 0, 0, 0], "https://b.example", "here").expect("set");
    assert!(written(&root).contains(r#"<text:span text:style-name="B">here</text:span>"#));
}

#[test]
fn remove_keeps_text_and_formatting() {
    let mut root = content(
        r#"<text:p>See <text:a xlink:type="simple" xlink:href="https://a.example"><text:span text:style-name="B">here</text:span> now</text:a>.</text:p>"#,
    );
    remove_link(&mut root, &[0, 0, 0, 1]).expect("removed");
    let out = written(&root);
    assert!(
        out.contains(
            r#"<text:p>See <text:span text:style-name="B">here</text:span> now.</text:p>"#
        ),
        "{out}"
    );
}

#[test]
fn refuses_range_across_paragraphs() {
    let mut root = content("<text:p>One</text:p><text:p>Two</text:p>");
    let before = root.clone();
    assert_eq!(
        make_link(
            &mut root,
            (&[0, 0, 0], 1),
            (&[0, 0, 1], 2),
            "https://example.com"
        ),
        Err(Refused::Structure)
    );
    assert!(root == before);
}

#[test]
fn refuses_a_range_inside_or_over_a_link() {
    let mut root = content(
        r#"<text:p>See <text:a xlink:type="simple" xlink:href="https://a.example">here</text:a>.</text:p>"#,
    );
    assert_eq!(
        make_link(&mut root, (&FIRST, 2), (&FIRST, 6), "https://example.com"),
        Err(Refused::Structure)
    );
}

#[test]
fn refuses_address_not_followable() {
    let mut root = content("<text:p>Run me</text:p>");
    let before = root.clone();
    for href in [
        "file:///etc/passwd",
        "javascript:alert(1)",
        "#",
        "",
        "smb://host/share",
    ] {
        assert_eq!(
            make_link(&mut root, (&FIRST, 0), (&FIRST, 3), href),
            Err(Refused::Address),
            "{href}"
        );
    }
    assert!(root == before);
    assert!(followable("https://example.com"));
    assert!(followable("mailto:me@example.com"));
    assert!(followable("#Chapter 2|outline"));
}

#[test]
fn the_link_at_a_place_is_found_with_its_path() {
    let root = content(
        r#"<text:p>See <text:span text:style-name="B"><text:a xlink:type="simple" xlink:href="https://a.example">here</text:a></text:span> and there</text:p>"#,
    );
    let paragraph = root.at(&FIRST).expect("paragraph");
    let (path, range, href) = odox_core::edit::link_at(paragraph, 5).expect("a link");
    assert_eq!(path, vec![1, 0]);
    assert_eq!(range, 4..8);
    assert_eq!(href, "https://a.example");
    assert!(odox_core::edit::link_at(paragraph, 1).is_none());
    assert!(
        odox_core::edit::link_at(paragraph, 8).is_some(),
        "at its end"
    );
}

#[test]
fn making_a_link_leaves_the_spaces_beside_it_as_written() {
    let mut root = content("<text:p>word more</text:p>");
    make_link(&mut root, (&FIRST, 0), (&FIRST, 4), "https://example.com").expect("made");
    let out = written(&root);
    assert!(out.contains("</text:a> more</text:p>"), "{out}");
}

#[test]
fn removing_a_link_in_a_span_leaves_the_span_as_written() {
    let mut root = content(
        r#"<text:p>See<text:span text:style-name="B"> big <text:a xlink:type="simple" xlink:href="https://a.example">here</text:a></text:span>.</text:p>"#,
    );
    remove_link(&mut root, &[0, 0, 0, 1, 1]).expect("removed");
    let out = written(&root);
    assert!(
        out.contains(r#"<text:span text:style-name="B"> big here</text:span>"#),
        "{out}"
    );
}

#[test]
fn a_mark_just_after_the_range_stays_outside_the_link() {
    let mut root = content(r#"<text:p>word<text:bookmark text:name="b"/> more</text:p>"#);
    make_link(&mut root, (&FIRST, 0), (&FIRST, 4), "https://example.com").expect("made");
    let out = written(&root);
    assert!(
        out.contains(r#"</text:a><text:bookmark text:name="b"/>"#),
        "{out}"
    );
}

#[test]
fn changing_part_of_a_links_text_keeps_the_rest_formatted() {
    let mut root = content(
        r#"<text:p><text:a xlink:type="simple" xlink:href="https://a.example"><text:span text:style-name="B">bold</text:span> plain</text:a></text:p>"#,
    );
    set_link(&mut root, &[0, 0, 0, 0], "https://a.example", "bold simple").expect("set");
    let out = written(&root);
    assert!(
        out.contains(r#"<text:span text:style-name="B">bold</text:span> simple</text:a>"#),
        "{out}"
    );
}

#[test]
fn at_the_meeting_of_two_links_the_caret_is_in_the_second() {
    let root = content(
        r#"<text:p><text:a xlink:type="simple" xlink:href="https://a.example">AAA</text:a><text:a xlink:type="simple" xlink:href="https://b.example">BBB</text:a></text:p>"#,
    );
    let paragraph = root.at(&FIRST).expect("paragraph");
    let (_, _, href) = odox_core::edit::link_at(paragraph, 3).expect("a link");
    assert_eq!(href, "https://b.example");
    let (_, _, href) = odox_core::edit::link_at(paragraph, 6).expect("a link");
    assert_eq!(href, "https://b.example");
}

#[test]
fn a_link_from_inside_a_named_range_leaves_its_id_on_one_part() {
    let mut root = content(r#"<text:p>a<text:meta xml:id="m1">one two</text:meta> b</text:p>"#);
    make_link(
        &mut root,
        (&[0, 0, 0], 5),
        (&[0, 0, 0], 10),
        "https://a.example",
    )
    .expect("made");
    assert_eq!(
        written(&root).matches("m1").count(),
        1,
        "{}",
        written(&root)
    );
}

#[test]
fn a_link_over_an_anchor_with_no_address_holds_no_other() {
    let mut root = content("<text:p>one <text:a>two</text:a> three</text:p>");
    make_link(
        &mut root,
        (&[0, 0, 0], 2),
        (&[0, 0, 0], 10),
        "https://a.example",
    )
    .expect("made");
    let written = written(&root);
    assert_eq!(written.matches("<text:a").count(), 1, "{written}");
    assert_eq!(text(root.at(&[0, 0, 0]).expect("it")), "one two three");
}

#[test]
fn spaces_in_a_web_address_are_encoded_and_in_a_places_name_kept() {
    let mut root = content("<text:p>word</text:p>");
    let whole = |root: &mut Element, href: &str| {
        let path = make_link(root, (&[0, 0, 0], 0), (&[0, 0, 0], 4), href).expect("made");
        let kept = root.at(&path).and_then(|a| a.attr(&Ns::Xlink, "href"));
        let kept = kept.expect("an address").to_owned();
        remove_link(root, &path).expect("taken off");
        kept
    };
    assert_eq!(
        whole(&mut root, "https://a.example/my file.html"),
        "https://a.example/my%20file.html"
    );
    assert_eq!(whole(&mut root, "#My Heading"), "#My Heading");
}
