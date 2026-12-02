//! The windows' copy of what they exchange with this app, generated into `ui/src/shared/types.ts`
//! from the Rust types, the events (`events.rs`) and the commands (`main.rs`), so nothing is written
//! twice. After a change there, `cargo test -p openlang` rewrites the file and fails until it is
//! committed.

use std::{
    any::TypeId,
    collections::{BTreeMap, HashSet},
    fs,
    path::Path,
};

use openlang_core::Error;
use ts_rs::{Config, TS, TypeVisitor};

use crate::{
    commands::{Platform, Snapshot},
    engine::DownloadTarget,
    events,
    history::{Entry, Summary},
    windows::Floating,
};

/// Every declared type reached from the roots, by name, so the file reads the same on each run.
struct Declarations {
    cfg: Config,
    seen: HashSet<TypeId>,
    out: BTreeMap<String, String>,
}

impl TypeVisitor for Declarations {
    fn visit<T: TS + 'static + ?Sized>(&mut self) {
        if !self.seen.insert(TypeId::of::<T>()) {
            return;
        }
        // Only types of their own have a declaration; `Option`, tuples and the like lead to one
        // through their parameters.
        if T::output_path().is_some() {
            let docs = T::docs().unwrap_or_default();
            let decl = format!("{docs}export {}\n", T::decl(&self.cfg));
            self.out.insert(T::ident(&self.cfg), decl);
        }
        T::visit_dependencies(self);
        T::visit_generics(self);
    }
}

fn generate() -> String {
    let mut types = Declarations {
        // Every number the windows get fits in a JavaScript number.
        cfg: Config::new().with_large_int("number"),
        seen: HashSet::new(),
        out: BTreeMap::new(),
    };
    // What commands take and return; what events carry comes from `events`.
    types.visit::<Snapshot>();
    types.visit::<Platform>();
    types.visit::<DownloadTarget>();
    types.visit::<Floating>();
    types.visit::<Entry>();
    types.visit::<Summary>();
    types.visit::<Error>();
    events::visit(&mut types);

    let mut file = String::from(
        "// Generated from the Rust types by `cargo test -p openlang` (app/src/bindings.rs). Do not edit.\n",
    );
    for decl in types.out.values() {
        file.push('\n');
        file.push_str(decl);
    }
    file.push_str("\n/** Every event the windows can listen to, with what it carries. */\nexport interface Events {\n");
    for (name, payload) in events::all(&types.cfg) {
        file.push_str(&format!("  {name}: {payload};\n"));
    }
    file.push_str("}\n\n/** Every command the windows can invoke. */\nexport type Command =\n");
    for name in crate::COMMANDS {
        file.push_str(&format!("  | '{name}'\n"));
    }
    file.push_str(";\n");
    file
}

#[test]
fn the_windows_types_match_the_rust_types() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui/src/shared/types.ts");
    let generated = generate();
    if fs::read_to_string(&path).ok().as_deref() != Some(generated.as_str()) {
        fs::write(&path, generated).unwrap();
        panic!("ui/src/shared/types.ts was stale and has been written again; commit it");
    }
}
