// live numbers come from the ram dashboard every tick like the official templates do,
// so the flash rewrite is once per minute only and no update shows a loading screen

use roomctl::engine;

#[test]
fn same_minute_feeds_ram_instead_of_rewriting_flash() {
    assert_eq!(
        engine::data_action("scene", 5, "scene|5", true),
        engine::DataAction::Feed,
        "mid-tick value moves must not trigger a flash rewrite, only a ram feed"
    );
}

#[test]
fn new_minute_rewrites_the_image_once() {
    assert_eq!(
        engine::data_action("scene", 5, "scene|4", true),
        engine::DataAction::Render,
        "live templates refresh once per minute, as the original design"
    );
}

#[test]
fn templates_without_live_tokens_never_re_render() {
    assert_eq!(
        engine::data_action("scene", 5, "", false),
        engine::DataAction::Render,
        "first frame once, then the loop runs from ram"
    );
    assert_eq!(
        engine::data_action("scene", 5, "scene|static_ram_loop", false),
        engine::DataAction::Feed,
        "pure templates loop in ram with zero reload"
    );
}
