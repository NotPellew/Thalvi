//! Resolve only whole, user-named app identities from the settled request.
use thalvi_desktop::control::Scene;

#[test]
fn preview_requires_a_named_app() {
    for (goal, name, found) in [
        ("Open Quartz and go forward", "QuArtZ", true),
        ("Öffne Bücher.", "BÜCHER", true),
        ("CalcPro is running", "Calc", false),
        ("reopen Quartz_1", "Quartz", false),
        ("Focus My Notes!", "my notes", true),
        ("do it", "it", false),
    ] {
        assert_eq!(Scene::named(goal, name), found, "{goal}");
    }
}
