use super::*;
#[derive(Default, Serialize, Deserialize)]
pub(super) struct Files {
    pub digests: Map<String, String>,
    pub facts: Map<String, Map<String, String>>,
    #[serde(skip)]
    pub parsed: Set<String>,
}
impl Files {
    pub fn memo<T: Serialize + serde::de::DeserializeOwned>(
        &mut self,
        file: &str,
        kind: &str,
        compute: impl FnOnce() -> T,
    ) -> T {
        let entry = self.facts.entry(file.into()).or_default();
        if let Some(value) = entry.get(kind).and_then(|v| serde_json::from_str(v).ok()) {
            return value;
        }
        self.parsed.insert(file.into());
        let value = compute();
        entry.insert(kind.into(), serde_json::to_string(&value).unwrap());
        value
    }
}
#[derive(Default)]
pub(super) struct Counters {
    pub total: usize,
    pub removed: usize,
    pub parsed: usize,
    pub linked: usize,
    pub documents: usize,
    pub manifests: usize,
    pub fallback: Set<String>,
}
impl Counters {
    pub fn add(&mut self, repo: &str, cache: &Files) {
        self.parsed += cache.parsed.len();
        for path in &cache.parsed {
            if path.ends_with(".ts") {
                self.fallback.insert(format!("{repo}:typescript_module"));
            } else if path.ends_with(".dart") {
                continue;
            } else if path.ends_with("pubspec.yaml")
                || path.ends_with("package.json")
                || path.ends_with("tsconfig.json")
                || path.ends_with("go.mod")
                || path.ends_with("-gen.yaml")
            {
                self.manifests += 1;
            } else if !path.ends_with(".go") {
                self.documents += 1;
            }
        }
    }
    pub fn value(&self) -> Value {
        json!({"parsedFiles":self.parsed,"reusedFiles":self.total.saturating_sub(self.parsed),"removedFiles":self.removed,"relinkedModules":self.linked,"parsedDocuments":self.documents,"parsedManifests":self.manifests,"fallbacks":self.fallback})
    }
}
