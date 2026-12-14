//! rect-gs VS.dxil PS.dxil|- OUT.dxil: the geometry stage victory-gpu gives a pipeline made for
//! rectangle lists (topology 17): victory-shader's `rect_list_gs` over the translated vertex shader
//! and, if the pipeline has one, the translated pixel shader (victory-gpu pipeline/host.rs, where it
//! makes `rect_gs`). A separate binary with a key of its own: vkback keys the stages it makes by this
//! binary's bytes, inside each translations database (vkback's row.rs, `rect_tool`).
use std::fs;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let [vs, ps, out] = a.as_slice() else {
        eprintln!("usage: rect-gs VS.dxil PS.dxil|- OUT.dxil");
        std::process::exit(2);
    };
    let vs = fs::read(vs).unwrap_or_else(|e| panic!("{vs}: {e}"));
    let ps = (ps != "-").then(|| fs::read(ps).unwrap_or_else(|e| panic!("{ps}: {e}")));
    match victory_shader::emit::rect_list_gs(&vs, ps.as_deref()) {
        Ok(gs) => fs::write(out, gs).unwrap_or_else(|e| panic!("{out}: {e}")),
        Err(e) => {
            eprintln!("rect_list_gs: {e}");
            std::process::exit(1);
        }
    }
}
