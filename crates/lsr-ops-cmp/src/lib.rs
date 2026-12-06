//! CMP operator family: containers, Packs, panels, outputs, cameras,
//! lights, PRD §6.
//!
//! **Status:** M3: `cmp.window` ([`window`]), an output with slices, warps,
//! masks, soft edges and test patterns; `cmp.panel` ([`panel`]) and the
//! widgets ([`widgets`]: Button, Slider, XY Pad, Field, List), which make
//! the interface perform mode shows (FR-P6). Pack instances (`cmp.pack_*`)
//! are registered by `lsr-core` from the project's Packs.

use lsr_core::registry::Registry;
use lsr_gpu::engine::OpLibrary;

pub mod panel;
pub mod widgets;
pub mod window;

/// Registers this family's operator schemas.
pub fn register(registry: &mut Registry) {
    let schemas = [window::schema(), panel::schema()]
        .into_iter()
        .chain(widgets::DEFS.iter().map(|d| (d.0)()));
    for schema in schemas {
        registry
            .register(schema)
            .expect("CMP operator schemas are valid and unique");
    }
}

/// Registers this family's implementations.
pub fn library(library: &mut OpLibrary) {
    library.add(window::TYPE_ID, window::create);
    library.add_sig(panel::TYPE_ID, panel::create);
    for (schema, create) in widgets::DEFS {
        library.add_sig(schema().type_id, create);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schemas_register_with_budgets_help_and_implementations() {
        let mut registry = Registry::default();
        register(&mut registry);
        let mut lib = OpLibrary::default();
        library(&mut lib);
        assert_eq!(registry.len(), 2 + widgets::DEFS.len());
        for op in registry.iter() {
            assert!(op.cook_budget_us > 0, "{} has a cook budget", op.type_id);
            assert!(!op.summary.is_empty());
            assert!(
                lib.contains(&op.type_id),
                "{} has an implementation",
                op.type_id
            );
            for p in &op.params {
                assert!(
                    !p.help.is_empty(),
                    "{}.{} has help text",
                    op.type_id,
                    p.name
                );
                p.validate(&p.default)
                    .unwrap_or_else(|e| panic!("{}: {e}", op.type_id));
            }
        }
    }
}
