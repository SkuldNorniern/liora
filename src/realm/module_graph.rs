//! Loading a module graph into a realm: parsing, early errors, export
//! resolution and the linking script.

use std::borrow::Cow;

use super::{DriverError, Realm, check_module_early_errors, link_error, module, module_error, module_link};
use crate::fast_hash::{HashMap, HashSet};
use crate::host::HostHooks;
use module::ModuleSource;

/// A module is identified by its URL and, for data modules, the `type` attribute it was imported with.
pub(super) fn identity(url: &str, kind: &str) -> String {
    if kind.is_empty() { url.to_string() } else { format!("{url}#type={kind}") }
}

struct Parsed<'a> {
    module: Cow<'a, ModuleSource>,
    text: std::rc::Rc<str>,
    program: crate::frontend::Module,
    requests: Vec<String>,
    info: module_link::ModuleInfo,
    dependencies: Vec<String>,
    order: Vec<(String, bool)>,
    data: Option<(String, String)>,
}

struct Walk<'a, 'b> {
    by_url: &'b HashMap<&'a str, &'a ModuleSource>,
    linked: &'b HashSet<String>,
    seen: HashSet<String>,
    order: Vec<Parsed<'a>>,
}

impl<'a> Walk<'a, '_> {
    fn visit(&mut self, url: &str, kind: &str) -> Result<(), DriverError> {
        let key = identity(url, kind);
        if self.linked.contains(&key) || !self.seen.insert(key.clone()) {
            return Ok(());
        }
        let Some(module) = self.by_url.get(url).copied() else {
            return Err(module_error(format!("module '{url}' was not loaded")));
        };
        if !kind.is_empty() {
            return self.visit_data(module, key, kind);
        }
        let mut parser = crate::frontend::Parser::new_module(&module.source);
        let mut program = parser
            .parse_module()
            .map_err(|error| DriverError::Parse { error, source: Some(module.source.clone()) })?;
        let requests = module::requests(&program);
        let kinds = module::request_kinds(&program).map_err(link_error)?;
        check_module_early_errors(&mut program, &module.source)?;
        let info = module_link::analyze(&program, &requests).map_err(link_error)?;
        if let Some(import) = program.items.iter().find_map(|item| match item {
            crate::frontend::ast::ModuleItem::Import(import) if import.phase == crate::frontend::ast::ImportPhase::Source => Some(import),
            _ => None,
        }) {
            return Err(module_error(format!("the module '{}' has no source phase", import.specifier)));
        }
        let mut dependencies = Vec::new();
        let order: Vec<(String, bool)> = module::evaluation_requests(&program)
            .into_iter()
            .filter_map(|(specifier, deferred)| {
                let resolved = module.resolved.get(&specifier)?;
                let kind = kinds.get(&specifier).map_or("", String::as_str);
                Some((identity(resolved, kind), deferred))
            })
            .collect();
        for specifier in &requests {
            let Some(resolved) = module.resolved.get(specifier) else {
                return Err(module_error(format!("cannot resolve '{specifier}' from '{url}'")));
            };
            let kind = kinds.get(specifier).map_or("", String::as_str);
            dependencies.push(identity(resolved, kind));
            self.visit(resolved, kind)?;
        }
        self.order.push(Parsed {
            module: Cow::Borrowed(module),
            text: parser.source_text(),
            program,
            requests,
            info,
            dependencies,
            order,
            data: None,
        });
        Ok(())
    }

    /// A module made of data: it exports the parsed text as its default.
    fn visit_data(&mut self, module: &'a ModuleSource, key: String, kind: &str) -> Result<(), DriverError> {
        let synthetic = ModuleSource {
            url: key.clone(),
            source: format!("export default __liora_data_value({});", module::js_string(&key)),
            resolved: Default::default(),
        };
        let mut parser = crate::frontend::Parser::new_module(&synthetic.source);
        let program = parser.parse_module().map_err(|error| DriverError::Parse { error, source: None })?;
        let info = module_link::analyze(&program, &[]).map_err(link_error)?;
        self.order.push(Parsed {
            text: parser.source_text(),
            module: Cow::Owned(synthetic),
            program,
            requests: Vec::new(),
            info,
            dependencies: Vec::new(),
            order: Vec::new(),
            data: Some((kind.to_string(), module.source.clone())),
        });
        Ok(())
    }
}

impl Realm {
    /// Parses, checks and links the modules of the graph rooted at `entry`, imported with the
    /// `type` attribute `kind`, that this realm has not linked yet, without evaluating any.
    pub(super) fn link_modules<H: HostHooks + 'static>(
        &mut self,
        host: &H,
        entry: &str,
        kind: &str,
        modules: &[ModuleSource],
    ) -> Result<(), DriverError> {
        self.ensure_helpers(host)?;
        self.install_intl(host)?;
        if !matches!(kind, "" | "json" | "text") {
            return Err(link_error(format!("unsupported import attribute type '{kind}'")));
        }
        let by_url: HashMap<&str, &ModuleSource> = modules.iter().map(|m| (m.url.as_str(), m)).collect();
        let mut walk = Walk { by_url: &by_url, linked: &self.modules, seen: HashSet::default(), order: Vec::new() };
        walk.visit(entry, kind)?;
        let order = walk.order;
        if order.is_empty() {
            return Ok(());
        }

        for parsed in &order {
            if let Some((kind, text)) = &parsed.data {
                let call = format!("__liora_data_module({}, {}, {});", module::js_string(kind), module::js_string(&parsed.module.url), module::js_string(text));
                self.run_script(host, &call).map_err(|error| link_error(error.to_string()))?;
            }
        }
        let mut known_infos = self.module_infos.clone();
        let mut known_requests = self.module_requests.clone();
        for parsed in &order {
            known_requests.insert(parsed.module.url.clone(), parsed.dependencies.clone());
            known_infos.insert(parsed.module.url.clone(), parsed.info.clone());
        }
        let graph = module_link::Graph { infos: &known_infos, resolved: &known_requests };
        for parsed in &order {
            graph.check(&parsed.module.url).map_err(link_error)?;
        }
        let namespaces: Vec<Vec<(String, String, Option<String>, bool)>> = order
            .iter()
            .map(|parsed| {
                graph
                    .namespace(&parsed.module.url)
                    .into_iter()
                    .map(|(name, found)| match found.binding {
                        module_link::Binding::Name(local) => (name, found.module, Some(local), false),
                        module_link::Binding::Namespace => (name, found.module, None, false),
                        module_link::Binding::DeferredNamespace => (name, found.module, None, true),
                    })
                    .collect()
            })
            .collect();

        let mut functions = Vec::new();
        let mut plan = Vec::new();
        for (Parsed { module, text, program, requests, info, dependencies, order, .. }, namespace) in order.into_iter().zip(namespaces) {
            // The module's functions carry this text: frames in it name the URL.
            let key = std::rc::Rc::as_ptr(&text) as *const u8 as usize;
            self.heap.script_names_by_text.insert(key, (module.url.clone(), 0));
            self.script_names.push((text, module.url.clone()));
            let (function, is_async) = module::wrap(program, &info).map_err(link_error)?;
            functions.push(Some(function));
            plan.push(module::Planned { module, requests, dependencies, order, is_async, namespace });
        }
        let script = module::graph_script(&plan);
        self.module_infos = known_infos;
        self.module_requests = known_requests;
        for planned in &plan {
            self.modules.insert(planned.module.url.clone());
        }
        self.run_script_spliced_at(host, &script, 0, |body| {
            module::splice(body, &mut functions);
            Ok(())
        })
    }
}
