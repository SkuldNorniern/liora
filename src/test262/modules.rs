use crate::host::ImportRequestId;
use crate::realm::{ModuleSource, Realm};
use crate::driver::DriverError;
use std::cell::RefCell;
use std::path::{Component, Path, PathBuf};

pub struct DynamicImport {
    pub kind: String,
    pub specifier: String,
    pub referrer: String,
    pub request: ImportRequestId,
}

pub enum LoadError {
    Syntax(String),
    Missing(String),
}

pub fn resolve(referrer: &Path, specifier: &str) -> Option<PathBuf> {
    if !(specifier.starts_with("./") || specifier.starts_with("../") || specifier.starts_with('/')) {
        return None;
    }
    let base = if specifier.starts_with('/') {
        PathBuf::new()
    } else {
        referrer.parent().unwrap_or(Path::new("")).to_path_buf()
    };
    let mut out = PathBuf::new();
    for part in base.join(specifier).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    Some(out)
}

/// Every module of the graph under `entry`, read from disk, each once and
/// keyed by its normalized path.
pub fn load_graph(entry: &Path, entry_kind: &str, linked: &dyn Fn(&str) -> bool) -> Result<Vec<ModuleSource>, LoadError> {
    let mut out: Vec<ModuleSource> = Vec::new();
    let mut visited: std::collections::HashSet<(String, String)> = Default::default();
    let mut pending = vec![(entry.to_path_buf(), entry_kind.to_string())];
    while let Some((path, kind)) = pending.pop() {
        let url = path.to_string_lossy().to_string();
        if !visited.insert((url.clone(), kind.clone())) {
            continue;
        }
        if linked(&Realm::module_identity(&url, &kind)) {
            if path == entry && !out.iter().any(|m| m.url == url) {
                out.push(ModuleSource { url, source: String::new(), resolved: Default::default() });
            }
            continue;
        }
        let source = match std::fs::read_to_string(&path) {
            Ok(source) => source,
            Err(_) if path != entry => continue,
            Err(e) => return Err(LoadError::Missing(format!("Cannot find module {url}: {e}"))),
        };
        let mut resolved = crate::fast_hash::HashMap::default();
        if kind.is_empty() {
            let requests = Realm::module_requests(&source).map_err(|e| LoadError::Syntax(e.to_string()))?;
            let types = Realm::module_request_types(&source).map_err(|e| LoadError::Syntax(e.to_string()))?;
            for specifier in requests {
                let Some(target) = resolve(&path, &specifier) else { continue };
                resolved.insert(specifier.clone(), target.to_string_lossy().to_string());
                pending.push((target, types.get(&specifier).cloned().unwrap_or_default()));
            }
        }
        match out.iter_mut().find(|m| m.url == url) {
            Some(existing) if kind.is_empty() => {
                existing.source = source;
                existing.resolved = resolved;
            }
            Some(_) => {}
            None => out.push(ModuleSource { url, source, resolved }),
        }
    }
    let first = out.iter().position(|m| m.url == entry.to_string_lossy()).unwrap_or(0);
    out.swap(0, first);
    Ok(out)
}

#[derive(Default)]
pub struct ImportQueue(pub RefCell<Vec<DynamicImport>>);

pub struct Failure {
    pub message: String,
    pub before_evaluation: bool,
}

impl Failure {
    pub fn runtime(error: DriverError) -> Failure {
        let before_evaluation = match &error {
            DriverError::Parse { .. } => true,
            DriverError::Diagnostic { diagnostics, .. } => {
                !diagnostics.is_empty() && diagnostics.iter().all(|d| d.code.starts_with("LIORA-PARSE") || d.code.starts_with("LIORA-EARLY"))
            }
            _ => false,
        };
        Failure { message: error.to_string(), before_evaluation }
    }
}

fn load_failure(error: LoadError) -> Failure {
    match error {
        LoadError::Syntax(message) => Failure { message, before_evaluation: true },
        LoadError::Missing(message) => Failure { message, before_evaluation: false },
    }
}

/// Completes the `import()` calls a test made, loading from disk as a host
/// would, until none are left.
pub fn pump_imports<H: crate::host::HostHooks + 'static>(
    realm: &mut Realm,
    host: &H,
    queue: &ImportQueue,
    test: &Path,
) -> Result<(), Failure> {
    loop {
        let requests = std::mem::take(&mut *queue.0.borrow_mut());
        if requests.is_empty() {
            return Ok(());
        }
        for request in requests {
            let referrer = if request.referrer.is_empty() { test.to_path_buf() } else { PathBuf::from(&request.referrer) };
            let result = match resolve(&referrer, &request.specifier) {
                None => Err(format!("Cannot resolve '{}'", request.specifier)),
                Some(target) => match load_graph(&target, &request.kind, &|url| realm.has_module(url)) {
                    Ok(graph) => Ok(graph),
                    Err(LoadError::Syntax(message)) | Err(LoadError::Missing(message)) => Err(message),
                },
            };
            realm.finish_import(host, request.request, result).map_err(Failure::runtime)?;
            realm.perform_microtask_checkpoint(host).map_err(Failure::runtime)?;
        }
    }
}

pub fn run_module<H: crate::host::HostHooks + 'static>(
    realm: &mut Realm,
    host: &H,
    queue: &ImportQueue,
    test: &Path,
) -> Result<(), Failure> {
    let graph = load_graph(test, "", &|url| realm.has_module(url)).map_err(load_failure)?;
    let entry = test.to_string_lossy();
    realm.run_modules(host, &entry, &graph).map_err(Failure::runtime)?;
    pump_imports(realm, host, queue, test)?;
    realm.check_module(host, &entry).map_err(Failure::runtime)
}
