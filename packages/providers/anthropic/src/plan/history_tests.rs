use contracts::catalog::{Effort, Pdf};
use contracts::tool::{Image, Media, Seen};

use super::*;
use crate::testing::selection;

#[test]
fn a_picture_a_call_gave_is_in_its_answer_and_an_old_one_is_no_attachment() {
    let image = Image {
        media_type: "image/png".into(),
        data: "AAAA".into(),
        width: 1,
        height: 1,
    };
    let conversation = [
        Message::User("Look.".into()),
        Message::ToolResult {
            id: "a".into(),
            content: "A shot.".into(),
            seen: vec![Seen {
                name: "shot".into(),
                media: Media::Picture(image),
            }],
            failed: false,
        },
    ];
    let mut model = selection("m", vec![Effort::Medium], Effort::Medium)
        .model()
        .clone();
    model.sight = Some(contracts::catalog::Sight {
        side: 10,
        area: 100,
        pdf: Pdf::Taken,
    });
    let request = Request::of(&conversation);
    let turn = since(&request, &model, 1, &["a".into()]).unwrap();
    let answered: Value = serde_json::from_str(&turn.results[0].1).unwrap();
    let shown = &answered["content"];
    let shown = shown.as_array().unwrap().last().unwrap();
    assert_eq!(
        (&shown["type"], &shown["mimeType"]),
        (&json!("image"), &json!("image/png"))
    );
    // It answers no other call.
    assert_eq!(since(&request, &model, 1, &["b".into()]), None);
    let past = whole(&request, &model).said;
    let kinds: Vec<_> = past.iter().map(|block| &block["type"]).collect();
    assert_eq!(kinds, ["text", "document", "text"]);
}
