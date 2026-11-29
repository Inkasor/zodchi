use crate::{flow_world::FlowWorld, harness::World};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

// JSON.stringify preserves insertion order. Keep that order in the recorded
// fixture bytes as well, including fields added to a package on later calls.
fn plan_bytes(plan: &Value) -> io::Result<Vec<u8>> {
    let encode = |v: &Value| serde_json::to_string(v).map_err(io::Error::other);
    let mut packages = Vec::new();
    for package in plan["packages"]
        .as_array()
        .ok_or_else(|| io::Error::other("missing packages"))?
    {
        let mut text = format!(
            "{{\"id\":{},\"args\":{}",
            encode(&package["id"])?,
            encode(&package["args"])?
        );
        if let Some(after) = package.get("after") {
            text.push_str(&format!(",\"after\":{}", encode(after)?));
        }
        text.push('}');
        packages.push(text);
    }
    let mut text = format!(
        "{{\"label\":{},\"repo\":{},\"packages\":[{}]",
        encode(&plan["label"])?,
        encode(&plan["repo"])?,
        packages.join(",")
    );
    if let Some(derived) = plan.get("derived") {
        text.push_str(&format!(",\"derived\":{}", encode(derived)?));
    }
    text.push('}');
    Ok(text.into_bytes())
}

fn args_bytes(name: &str, repo: &Path, file: &str) -> io::Result<Vec<u8>> {
    Ok(format!(
        "{{\"label\":{},\"brief\":\"brief\",\"repo\":{},\"files\":[{}]}}",
        serde_json::to_string(name)?,
        serde_json::to_string(repo)?,
        serde_json::to_string(file)?
    )
    .into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave_fixture_json_uses_node_insertion_order() -> io::Result<()> {
        let mut plan = json!({"label":"wave","repo":"repo","packages":[
            {"id":"a","args":"a.json"}, {"id":"b","args":"b.json","after":["a"]}
        ]});
        assert_eq!(
            String::from_utf8(plan_bytes(&plan)?).unwrap(),
            r#"{"label":"wave","repo":"repo","packages":[{"id":"a","args":"a.json"},{"id":"b","args":"b.json","after":["a"]}]}"#
        );
        plan["packages"][0]["after"] = json!([]);
        plan["derived"] = json!(["src/a"]);
        assert_eq!(
            String::from_utf8(plan_bytes(&plan)?).unwrap(),
            r#"{"label":"wave","repo":"repo","packages":[{"id":"a","args":"a.json","after":[]},{"id":"b","args":"b.json","after":["a"]}],"derived":["src/a"]}"#
        );
        Ok(())
    }
}

pub fn validate(bin: &Path, out: &Path, scratch: Option<&Path>) -> io::Result<()> {
    let mut w = World::for_scenario(out, scratch, "flow-wave-validate")?;
    let result = (|| -> io::Result<()> {
        let f = FlowWorld::create(&mut w)?;
        let plan_file = w.dir.join("wave.json");
        let files: Vec<_> = ["a", "b", "c"]
            .iter()
            .map(|name| w.dir.join(format!("{name}.json")))
            .collect();
        for (name, file) in ["a", "b", "c"].iter().zip(&files) {
            fs::write(file, args_bytes(name, &f.repo, &format!("src/{name}"))?)?;
        }
        let mut plan = json!({"label":"wave","repo":f.repo,"packages":[
            {"id":"a","args":files[0]}, {"id":"b","args":files[1],"after":["a"]}, {"id":"c","args":files[2],"after":["b"]}
        ]});
        let exe = bin.join(if cfg!(windows) {
            "zodchi.exe"
        } else {
            "zodchi"
        });
        let run = |w: &mut World, plan: &Value| -> io::Result<(i32, Value)> {
            fs::write(&plan_file, plan_bytes(plan)?)?;
            let args = vec![
                "flow".into(),
                "wave".into(),
                "validate".into(),
                plan_file.to_string_lossy().into_owned(),
            ];
            let (code, text, _) = w.command(&exe, &args, &f.repo)?;
            Ok((code, serde_json::from_str(&text).unwrap_or(Value::Null)))
        };
        let (code, value) = run(&mut w, &plan)?;
        w.assertion("valid plan accepted".into(), code == 0)?;
        w.assertion(
            "layers are reported".into(),
            value["layers"] == json!([["a"], ["b"], ["c"]]),
        )?;
        w.assertion(
            "frontier is reported".into(),
            value["frontier"] == json!(["a"]),
        )?;
        plan["packages"][0]["after"] = json!(["c"]);
        let (code, _) = run(&mut w, &plan)?;
        w.assertion("cycle refused".into(), code != 0)?;
        plan["packages"][0]["after"] = json!(["unknown"]);
        let (code, _) = run(&mut w, &plan)?;
        w.assertion("unknown dependency refused".into(), code != 0)?;
        plan["packages"][0]["after"] = json!([]);
        plan["packages"][0]["args"] = json!(w.dir.join("missing.json"));
        let (code, _) = run(&mut w, &plan)?;
        w.assertion("missing args refused".into(), code != 0)?;
        plan["packages"][0]["args"] = json!(files[0]);
        fs::write(&files[1], args_bytes("b", &f.repo, "src/a")?)?;
        plan["packages"][1]["after"] = json!([]);
        let (code, _) = run(&mut w, &plan)?;
        w.assertion("parallel overlap refused".into(), code != 0)?;
        plan["derived"] = json!(["src/a"]);
        let (code, _) = run(&mut w, &plan)?;
        w.assertion("derived overlap accepted".into(), code == 0)?;
        plan["derived"] = json!([]);
        plan["packages"][1]["after"] = json!(["a"]);
        let (code, _) = run(&mut w, &plan)?;
        w.assertion("ordered overlap accepted".into(), code == 0)
    })();
    let verdict = match &result {
        Ok(()) => "pass",
        Err(e) if e.to_string().contains("STATUS_DLL_INIT_FAILED") => "blocked",
        Err(_) => "fail",
    };
    fs::write(
        out.join("flow-wave-validate.json"),
        serde_json::to_vec_pretty(
            &json!({"scenario":"flow-wave-validate","root":w.root,"commands":w.commands,"assertions":w.assertions,"verdict":verdict}),
        )?,
    )?;
    result
}
