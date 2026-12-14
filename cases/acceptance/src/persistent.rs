//! No account or network. The shipping gateway talks to the Rust stdio peer.
use crate::lab::*;
pub fn run() {
    scenario(
        "The workflow resolves persistent only for Codex, including the Astra alias",
        &[638],
        || {
            let l = Lab::new();
            for level in ["max", "persistent"] {
                let token = format!("p1_astra_{level}_sonnet_medium_haiku_low_luna_medium");
                assert_eq!(
                    l.native(&["preset", &token, "plan"]).ok().text(),
                    format!("--provider codex --model gpt-6.3-astra --effort {level}")
                );
            }
            l.native(&[
                "preset",
                "p1_opus_persistent_sonnet_medium_haiku_low_luna_medium",
                "plan",
            ])
            .fail();
            for name in ["astra", "gpt-6.3-astra", "opus", "claude-sonnet-5-5"] {
                l.write("workflow.txt", format!("my build plan {name} persistent\n"));
                let reply = l.native(&["workflow", "workflow.txt", "my", "build", "plan"]);
                if name == "astra" || name == "gpt-6.3-astra" {
                    assert_eq!(
                        reply.ok().text(),
                        "--provider codex --model gpt-6.3-astra --effort persistent"
                    );
                } else {
                    reply.fail();
                }
            }
        },
    );
}
