//! The capabilities an operator declares for a model.
use cyberfriend_core::app::reasoning::capabilities::ModelCapability;
use cyberfriend_server::composition::declared_capabilities;

use crate::support::settings;

/// The value adds to what the model is known to do. Replacing it would mean that switching on tool
/// calling withdraws `chat`, and the process would refuse the model for that three stages later.
#[test]
fn declaring_a_capability_does_not_withdraw_the_others() {
    let settings = settings(&[
        ("CHAT_MODEL", "gpt-4o"),
        ("CHAT_MODEL_CAPABILITIES", "tool_calling"),
    ]);
    let declared = declared_capabilities(&settings).unwrap().unwrap();
    assert!(
        declared.contains(&ModelCapability::ToolCalling),
        "{declared:?}"
    );
    assert!(declared.contains(&ModelCapability::Chat), "{declared:?}");
}

#[test]
fn an_unknown_capability_is_still_a_boot_failure() {
    let settings = settings(&[("CHAT_MODEL_CAPABILITIES", "tool_callling")]);
    let refused = declared_capabilities(&settings).unwrap_err().to_string();
    assert!(refused.contains("unknown model capability"), "{refused}");
}
