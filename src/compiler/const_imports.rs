//! Resolve compile-time import namespaces from source modules.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::ast::{ModuleRef, Program, Stmt, UseItem};
use crate::compiler::const_eval::{CompileTimeModule, ConstContext, ConstImports};
use crate::compiler::module_interface::{
    self, canonical_json_bytes, const_value_json, digest_bytes,
};
use crate::compiler::module_resolve::{
    self, StringModuleSpec, classify_string_module, import_bind_name, locate_file_import,
    locate_package_entry, locate_package_module,
};
use crate::parser::Parser;
use crate::value::Value;

pub trait ConstImportSource {
    fn package_id(&self) -> &str;
    fn package_root(&self) -> Option<&Path>;
    fn import_base(&self) -> &Path;
    fn is_builtin(&self, name: &str) -> bool;
    fn dep(&self, parent: &str, name: &str) -> Option<(PathBuf, String)>;
    fn is_file(&self, path: &Path) -> bool;
    fn read(&self, path: &Path) -> Result<String, String>;
}

struct ImportCx<'a, S: ConstImportSource> {
    source: &'a S,
    package_id: String,
    package_root: Option<PathBuf>,
    import_base: PathBuf,
}

impl<'a, S: ConstImportSource> ImportCx<'a, S> {
    fn from_source(source: &'a S) -> Self {
        Self {
            source,
            package_id: source.package_id().to_string(),
            package_root: source.package_root().map(Path::to_path_buf),
            import_base: source.import_base().to_path_buf(),
        }
    }

    fn is_builtin(&self, name: &str) -> bool {
        self.source.is_builtin(name)
    }

    fn dep(&self, name: &str) -> Option<(PathBuf, String)> {
        self.source.dep(&self.package_id, name)
    }

    fn is_file(&self, path: &Path) -> bool {
        self.source.is_file(path)
    }

    fn read(&self, path: &Path) -> Result<String, String> {
        self.source.read(path)
    }
}

pub fn collect(
    program: &Program,
    source: &impl ConstImportSource,
    visiting: &mut BTreeSet<String>,
) -> Result<ConstImports, String> {
    collect_in(program, &ImportCx::from_source(source), visiting)
}

pub fn fingerprint(imports: &ConstImports) -> String {
    let mut values = serde_json::Map::new();
    for (name, value) in &imports.values {
        if let Ok(encoded) = const_value_json(value) {
            values.insert(name.clone(), encoded);
        }
    }
    let mut modules = serde_json::Map::new();
    for (name, module) in &imports.modules {
        let mut fields = serde_json::Map::new();
        for (field, value) in &module.values {
            if let Ok(encoded) = const_value_json(value) {
                fields.insert(field.clone(), encoded);
            }
        }
        modules.insert(name.clone(), serde_json::Value::Object(fields));
    }
    digest_bytes(&canonical_json_bytes(&serde_json::json!({
        "modules": modules,
        "values": values,
    })))
}

fn collect_in<S: ConstImportSource>(
    program: &Program,
    cx: &ImportCx<'_, S>,
    visiting: &mut BTreeSet<String>,
) -> Result<ConstImports, String> {
    let mut imported = ConstImports::default();
    for located in &program.stmts {
        match &located.stmt {
            Stmt::Use { module, items } => {
                let values = match module {
                    ModuleRef::Qualified(parts) => {
                        let parts = parts.iter().map(String::as_str).collect::<Vec<_>>();
                        load_module_consts(cx, &parts, visiting)?
                    }
                    ModuleRef::FilePath { path, attrs } => match classify_string_module(path) {
                        StringModuleSpec::Package(mut parts) => {
                            parts.extend(attrs.iter().cloned());
                            let parts = parts.iter().map(String::as_str).collect::<Vec<_>>();
                            load_module_consts(cx, &parts, visiting)?
                        }
                        StringModuleSpec::File => load_file_consts(cx, path, visiting)?,
                    },
                };
                if let Some(values) = values {
                    import_use_items(items, &values, &mut imported.values);
                }
            }
            Stmt::Import {
                path,
                path_is_string,
                alias,
            } => {
                let resolved = if *path_is_string {
                    match classify_string_module(path) {
                        StringModuleSpec::Package(parts) => {
                            let parts = parts.iter().map(String::as_str).collect::<Vec<_>>();
                            load_module_consts(cx, &parts, visiting)?
                        }
                        StringModuleSpec::File => load_file_consts(cx, path, visiting)?,
                    }
                } else {
                    load_module_consts(cx, &path.split('.').collect::<Vec<_>>(), visiting)?
                };
                if let Some(values) = resolved {
                    let bind = import_bind_name(path, *path_is_string, alias.as_deref());
                    imported
                        .modules
                        .insert(bind.clone(), CompileTimeModule::new(bind, values));
                }
            }
            _ => {}
        }
    }
    Ok(imported)
}

fn load_module_consts<S: ConstImportSource>(
    cx: &ImportCx<'_, S>,
    parts: &[&str],
    visiting: &mut BTreeSet<String>,
) -> Result<Option<HashMap<String, Value>>, String> {
    let Some(first) = parts.first().copied() else {
        return Ok(None);
    };
    if cx.is_builtin(first) {
        return Ok(None);
    }
    let (package_id, root, module_parts, entry_name) =
        if let Some((root, package_id)) = cx.dep(first) {
            (package_id, root, &parts[1..], Some(first))
        } else if let Some(root) = cx.package_root.clone() {
            (cx.package_id.clone(), root, parts, None)
        } else {
            return Ok(None);
        };
    let file = if module_parts.is_empty() {
        let declared = declared_entry(cx, &root)?;
        locate_package_entry(
            &root,
            entry_name.unwrap_or(first),
            declared.as_deref(),
            |path| Ok::<_, String>(cx.is_file(path)),
        )?
    } else {
        locate_package_module(&root, module_parts, |path| {
            Ok::<_, String>(cx.is_file(path))
        })?
    };
    let Some(file) = file else {
        return Ok(None);
    };
    consts_of_file(cx.source, &package_id, Some(root), &file, visiting)
}

fn load_file_consts<S: ConstImportSource>(
    cx: &ImportCx<'_, S>,
    path: &str,
    visiting: &mut BTreeSet<String>,
) -> Result<Option<HashMap<String, Value>>, String> {
    let file = locate_file_import(&cx.import_base, path, |candidate| {
        Ok::<_, String>(cx.is_file(candidate))
    })?;
    let Some(file) = file else {
        return Ok(None);
    };
    consts_of_file(
        cx.source,
        &cx.package_id,
        cx.package_root.clone(),
        &file,
        visiting,
    )
}

fn consts_of_file<S: ConstImportSource>(
    source: &S,
    package_id: &str,
    package_root: Option<PathBuf>,
    file: &Path,
    visiting: &mut BTreeSet<String>,
) -> Result<Option<HashMap<String, Value>>, String> {
    let canonical = std::fs::canonicalize(file).unwrap_or_else(|_| lexical_normalize(file));
    let key = format!(
        "{package_id}:{}",
        canonical.to_string_lossy().replace('\\', "/")
    );
    if visiting.len() >= 128 {
        return Err("compile-time import nesting is too deep (possible import cycle)".into());
    }
    if !visiting.insert(key.clone()) {
        return Ok(Some(HashMap::new()));
    }
    let text = source.read(file)?;
    let program = Parser::parse(&text).map_err(|error| error.to_string())?;
    let nested = ImportCx {
        source,
        package_id: package_id.to_string(),
        package_root,
        import_base: file
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf),
    };
    let imported = collect_in(&program, &nested, visiting)?;
    visiting.remove(&key);
    let consts =
        ConstContext::build_with_imports(&program, imported).map_err(|error| error.to_string())?;
    Ok(Some(
        module_interface::compile_time_values(&module_interface::exports_of(&program, &consts)?)?
            .into_iter()
            .collect(),
    ))
}

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn declared_entry<S: ConstImportSource>(
    cx: &ImportCx<'_, S>,
    root: &Path,
) -> Result<Option<String>, String> {
    let manifest = root.join("Optive.toml");
    if !cx.is_file(&manifest) {
        return Ok(None);
    }
    let text = cx.read(&manifest)?;
    module_resolve::declared_package_entry(&text)
}

fn import_use_items(
    items: &[UseItem],
    values: &HashMap<String, Value>,
    dest: &mut HashMap<String, Value>,
) {
    for item in items {
        if let Some(value) = values.get(&item.name) {
            dest.insert(
                item.alias.clone().unwrap_or_else(|| item.name.clone()),
                value.clone(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::fs;

    struct FakeSource {
        package_root: PathBuf,
        deps: HashMap<String, (PathBuf, String)>,
        files: HashMap<PathBuf, String>,
    }

    impl ConstImportSource for FakeSource {
        fn package_id(&self) -> &str {
            "__root__"
        }

        fn package_root(&self) -> Option<&Path> {
            Some(&self.package_root)
        }

        fn import_base(&self) -> &Path {
            &self.package_root
        }

        fn is_builtin(&self, _name: &str) -> bool {
            false
        }

        fn dep(&self, _parent: &str, name: &str) -> Option<(PathBuf, String)> {
            self.deps.get(name).cloned()
        }

        fn is_file(&self, path: &Path) -> bool {
            self.files.contains_key(path)
        }

        fn read(&self, path: &Path) -> Result<String, String> {
            self.files
                .get(path)
                .cloned()
                .ok_or_else(|| format!("missing {}", path.display()))
        }
    }

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "optive-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).unwrap();
        root
    }

    #[test]
    fn invalid_declared_entry_is_propagated() {
        let root = temp_root("const_bad_entry");
        let dep = root.join("bad");
        fs::create_dir_all(&dep).unwrap();
        let manifest = dep.join("Optive.toml");
        let text = "[package]\nname = \"bad\"\nentry = \"../outside.tive\"\n";
        fs::write(&manifest, text).unwrap();
        let source = FakeSource {
            package_root: root.clone(),
            deps: HashMap::from([("bad".to_string(), (dep.clone(), "bad-id".to_string()))]),
            files: HashMap::from([(manifest, text.to_string())]),
        };
        let program = Parser::parse("import \"bad\" as b\n").unwrap();
        let err = collect(&program, &source, &mut BTreeSet::new()).unwrap_err();
        assert!(err.contains("invalid [package].entry"), "{err}");
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_declared_entry_does_not_fall_back_to_src_main() {
        let root = temp_root("const_missing_entry");
        let dep = root.join("bad");
        fs::create_dir_all(&dep).unwrap();
        let manifest = dep.join("Optive.toml");
        let text = "[package]\nname = \"bad\"\nentry = \"missing.tive\"\n";
        fs::write(&manifest, text).unwrap();
        let fallback = dep.join("src/main.tive");
        let source = FakeSource {
            package_root: root.clone(),
            deps: HashMap::from([("bad".to_string(), (dep.clone(), "bad-id".to_string()))]),
            files: HashMap::from([
                (manifest, text.to_string()),
                (fallback, "export let value = 42\n".to_string()),
            ]),
        };
        let program = Parser::parse("import \"bad\" as b\n").unwrap();
        let imports = collect(&program, &source, &mut BTreeSet::new()).unwrap();
        assert!(
            imports.modules.is_empty(),
            "declared entry is missing; must not fall back to src/main.tive"
        );
        let _ = fs::remove_dir_all(&root);
    }
}
