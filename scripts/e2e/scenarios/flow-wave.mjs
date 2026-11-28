import fs from "node:fs";
import path from "node:path";

export default function register({ scenario, flowWorld, zodchi }) {
  scenario("flow-wave-validate", "validate wave layers, dependencies and parallel claims", async t => {
    const f = flowWorld(t, "flow-wave-validate");
    const planFile = path.join(f.w.dir, "wave.json");
    const args = (name, files) => {
      const file = path.join(f.w.dir, `${name}.json`);
      fs.writeFileSync(file, JSON.stringify({ label: name, brief: "brief", repo: f.r, files }));
      return file;
    };
    const a = args("a", ["src/a"]), b = args("b", ["src/b"]), c = args("c", ["src/c"]);
    const plan = { label: "wave", repo: f.r, packages: [
      { id: "a", args: a }, { id: "b", args: b, after: ["a"] }, { id: "c", args: c, after: ["b"] },
    ] };
    const run = async () => {
      fs.writeFileSync(planFile, JSON.stringify(plan));
      return zodchi(t, f.w, ["flow", "wave", "validate", planFile], { cwd: f.r, env: f.w.env });
    };
    let result = await run();
    t.eq(result.code, 0, "valid plan accepted");
    t.eq(result.json?.layers, [["a"], ["b"], ["c"]], "layers are reported");
    t.eq(result.json?.frontier, ["a"], "frontier is reported");
    plan.packages[0].after = ["c"];
    t.ok((await run()).code !== 0, "cycle refused");
    plan.packages[0].after = ["unknown"];
    t.ok((await run()).code !== 0, "unknown dependency refused");
    plan.packages[0].after = [];
    plan.packages[0].args = path.join(f.w.dir, "missing.json");
    t.ok((await run()).code !== 0, "missing args refused");
    plan.packages[0].args = a;
    fs.writeFileSync(b, JSON.stringify({ label: "b", brief: "brief", repo: f.r, files: ["src/a"] }));
    plan.packages[1].after = [];
    t.ok((await run()).code !== 0, "parallel overlap refused");
    plan.derived = ["src/a"];
    t.eq((await run()).code, 0, "derived overlap accepted");
    plan.derived = [];
    plan.packages[1].after = ["a"];
    t.eq((await run()).code, 0, "ordered overlap accepted");
  });
}
