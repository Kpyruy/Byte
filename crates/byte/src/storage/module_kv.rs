use std::collections::BTreeMap;

const MAX_KEYS: usize = 1024;
const MAX_VALUE: usize = 2048;

#[derive(Default)]
pub(crate) struct ModuleKv(BTreeMap<(String, i64, String), Vec<u8>>);

impl ModuleKv {
    pub(crate) fn read(&self, module: &str, account: i64, key: &str) -> Option<Vec<u8>> {
        self.0.get(&(module.into(), account, key.into())).cloned()
    }

    pub(crate) fn write(&mut self, module: &str, account: i64, key: &str, value: Vec<u8>) -> bool {
        let key = (module.into(), account, key.into());
        if value.len() > MAX_VALUE || (self.0.len() >= MAX_KEYS && !self.0.contains_key(&key)) {
            return false;
        }
        self.0.insert(key, value);
        true
    }
}
