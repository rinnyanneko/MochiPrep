//! What turning a switch on tells the model, so the owner need not write it in the strategy notes.

use mochi_ai::{
    build_multi_system_prompt, build_system_prompt, with_news, with_staged_exit, with_trailing_exit,
};
use mochi_domain::StagedExit;

/// Notes written for a stop loss and a target would otherwise have every entry refused, since an
/// agent with another exit may not send them.
#[test]
fn another_exit_says_how_to_read_notes_that_name_a_stop_loss_or_target() {
    let staged = |count| {
        let exit = StagedExit { count, exact: true };
        with_staged_exit(build_system_prompt(false), Some(&exit))
    };
    let three = staged(3);
    assert!(
        three.contains("a stop distance in them is stage 1's callback, and a target is where the last stage starts"),
        "{three}"
    );
    // The only stage starts at once, so there is nowhere for a target to go.
    let one = staged(1);
    assert!(
        one.contains(
            "a stop distance in them is stage 1's callback, and a target has no place here"
        ),
        "{one}"
    );

    let trail = with_trailing_exit(build_system_prompt(true), true);
    assert!(
        trail.contains("A target in the strategy notes is where trailing starts: give it as the activationPrice"),
        "{trail}"
    );
}

#[test]
fn news_rules_come_only_with_the_switch() {
    for system in [build_system_prompt(false), build_multi_system_prompt(true)] {
        assert_eq!(with_news(system.clone(), false), system);
        let told = with_news(system.clone(), true);
        assert!(told.starts_with(&system), "{told}");
        for text in [
            "central bank",
            "Compare each publishedAt with currentTime",
            "does not tell its result. Never guess it.",
            "no calendar of coming events",
        ] {
            assert!(told.contains(text), "{text}: {told}");
        }
    }
}
