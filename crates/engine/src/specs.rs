//! 简易规格表：引擎测试与小工具使用，生产环境由 `yixin_data::InstrumentSpecs` 提供。

use std::collections::HashMap;

use yixin_core::{InstrumentId, InstrumentSpec, SpecSource};

#[derive(Debug, Clone, Default)]
pub struct SimpleSpecs {
    by_id: HashMap<InstrumentId, InstrumentSpec>,
    by_product: HashMap<String, InstrumentSpec>,
}

impl SimpleSpecs {
    pub fn new(specs: Vec<InstrumentSpec>) -> Self {
        let mut s = SimpleSpecs::default();
        for spec in specs {
            s.add(spec);
        }
        s
    }

    pub fn add(&mut self, spec: InstrumentSpec) {
        self.by_product.insert(spec.id.product(), spec.clone());
        self.by_id.insert(spec.id.clone(), spec);
    }
}

impl SpecSource for SimpleSpecs {
    fn spec(&self, id: &InstrumentId) -> Option<InstrumentSpec> {
        self.by_id
            .get(id)
            .or_else(|| self.by_product.get(&id.product()))
            .cloned()
    }
}
