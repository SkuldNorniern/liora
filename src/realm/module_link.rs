//! Static semantics of a module graph: what each module declares, which
//! early errors its text has, and how its imports resolve.

use crate::fast_hash::{HashMap, HashSet};
use crate::frontend::ast::*;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    Name(String),
    Namespace,
    DeferredNamespace,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub module: String,
    pub binding: Binding,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Resolution {
    Found(Resolved),
    NotFound,
    Ambiguous,
}

/// What a module exports and imports, by request index.
#[derive(Debug, Default, Clone)]
pub struct ModuleInfo {
    pub requested: Vec<String>,
    /// (exported name, local binding)
    pub locals: Vec<(String, String)>,
    /// (exported name, request, imported name; `None` for a namespace)
    pub indirect: Vec<(String, usize, Option<String>)>,
    pub stars: Vec<usize>,
    /// (request, imported name; `None` for a namespace)
    pub imports: Vec<(usize, Option<String>)>,
    pub hoisted_default: bool,
    /// Exported names that stand for an `import defer * as` binding.
    pub deferred_names: Vec<String>,
}

fn pattern_names(declarations: &[VarDeclarator]) -> Vec<String> {
    declarations.iter().flat_map(|d| d.binding.names().into_iter().map(str::to_string)).collect()
}

fn lexical_declaration_names(statement: &Statement, out: &mut Vec<String>) {
    match statement {
        Statement::LetDecl(d) => out.extend(pattern_names(&d.declarations)),
        Statement::ConstDecl(d) => out.extend(pattern_names(&d.declarations)),
        Statement::ClassDecl(c) => out.push(c.name.clone()),
        Statement::FunctionDecl(f) => out.push(f.name.clone()),
        _ => {}
    }
}

fn var_names(statement: &Statement, out: &mut Vec<String>) {
    let mut set = HashSet::default();
    super::module::hoisted_names_of(statement, &mut set);
    if !matches!(statement, Statement::FunctionDecl(_)) {
        out.extend(set);
    }
}

fn syntax(message: impl Into<String>) -> String {
    message.into()
}

pub fn analyze(module: &Module, requested: &[String]) -> Result<ModuleInfo, String> {
    let request_of = |specifier: &str| requested.iter().position(|s| s == specifier).unwrap_or(0);
    let mut info = ModuleInfo { requested: requested.to_vec(), ..ModuleInfo::default() };
    let mut lexical: Vec<String> = Vec::new();
    let mut vars: Vec<String> = Vec::new();
    // local name -> (request, imported name)
    let mut imported: HashMap<String, (usize, Option<String>)> = HashMap::default();
    let mut exported_bindings: Vec<String> = Vec::new();
    let mut exported_names: Vec<String> = Vec::new();
    let mut add_export = |names: &mut Vec<String>, name: &str| -> Result<(), String> {
        if names.iter().any(|n| n == name) {
            return Err(syntax(format!("duplicate export of '{name}'")));
        }
        names.push(name.to_string());
        Ok(())
    };
    let mut pending_named: Vec<(String, String)> = Vec::new();
    let mut deferred_locals: Vec<String> = Vec::new();
    for item in &module.items {
        match item {
            ModuleItem::Statement(statement) => {
                lexical_declaration_names(statement, &mut lexical);
                var_names(statement, &mut vars);
            }
            ModuleItem::Import(import) => {
                let request = request_of(&import.specifier);
                let mut bind = |local: &str, name: Option<String>| -> Result<(), String> {
                    if local == "eval" || local == "arguments" {
                        return Err(syntax(format!("'{local}' cannot be an import binding")));
                    }
                    lexical.push(local.to_string());
                    imported.insert(local.to_string(), (request, name.clone()));
                    info.imports.push((request, name));
                    Ok(())
                };
                if let Some(local) = &import.default {
                    bind(local, Some("default".into()))?;
                }
                if let Some(local) = &import.namespace {
                    bind(local, None)?;
                    if import.phase == ImportPhase::Defer {
                        deferred_locals.push(local.clone());
                    }
                }
                for (name, local) in &import.named {
                    bind(local, Some(name.clone()))?;
                }
            }
            ModuleItem::Export(ExportDecl::Declaration(statement)) => {
                lexical_declaration_names(statement, &mut lexical);
                var_names(statement, &mut vars);
                let mut names = Vec::new();
                if let Statement::VarDecl(d) = statement {
                    names.extend(pattern_names(&d.declarations));
                } else {
                    lexical_declaration_names(statement, &mut names);
                    var_names(statement, &mut names);
                    names.sort();
                    names.dedup();
                }
                for name in names {
                    add_export(&mut exported_names, &name)?;
                    info.locals.push((name.clone(), name));
                }
            }
            ModuleItem::Export(ExportDecl::DefaultDeclaration(statement)) => {
                lexical_declaration_names(statement, &mut lexical);
                add_export(&mut exported_names, "default")?;
                let mut names = Vec::new();
                lexical_declaration_names(statement, &mut names);
                let local = names.into_iter().next().unwrap_or_default();
                info.hoisted_default = local == super::module::DEFAULT_BINDING;
                info.locals.push(("default".into(), local));
            }
            ModuleItem::Export(ExportDecl::Default(_)) => {
                add_export(&mut exported_names, "default")?;
                info.locals.push(("default".into(), super::module::DEFAULT_BINDING.into()));
            }
            ModuleItem::Export(ExportDecl::Named { specifiers, from: None }) => {
                for (local, exported) in specifiers {
                    add_export(&mut exported_names, exported)?;
                    pending_named.push((local.clone(), exported.clone()));
                    exported_bindings.push(local.clone());
                }
            }
            ModuleItem::Export(ExportDecl::Named { specifiers, from: Some(from) }) => {
                let request = request_of(from);
                for (name, exported) in specifiers {
                    add_export(&mut exported_names, exported)?;
                    info.indirect.push((exported.clone(), request, Some(name.clone())));
                }
            }
            ModuleItem::Export(ExportDecl::All { from, alias: Some(alias) }) => {
                add_export(&mut exported_names, alias)?;
                info.indirect.push((alias.clone(), request_of(from), None));
            }
            ModuleItem::Export(ExportDecl::All { from, alias: None }) => info.stars.push(request_of(from)),
        }
    }
    let mut seen: HashSet<&str> = HashSet::default();
    for name in &lexical {
        if !seen.insert(name) {
            return Err(syntax(format!("identifier '{name}' has already been declared")));
        }
    }
    if let Some(name) = vars.iter().find(|name| seen.contains(name.as_str())) {
        return Err(syntax(format!("identifier '{name}' has already been declared")));
    }
    for (local, exported) in pending_named {
        if let Some((request, name)) = imported.get(&local) {
            if name.is_none() && deferred_locals.contains(&local) {
                info.deferred_names.push(exported.clone());
            }
            info.indirect.push((exported, *request, name.clone()));
        } else if lexical.contains(&local) || vars.contains(&local) {
            info.locals.push((exported, local));
        } else {
            return Err(syntax(format!("export '{local}' is not declared in the module")));
        }
    }
    Ok(info)
}

pub struct Graph<'a> {
    pub infos: &'a HashMap<String, ModuleInfo>,
    pub resolved: &'a HashMap<String, Vec<String>>,
}

impl Graph<'_> {
    fn request(&self, url: &str, index: usize) -> Option<&str> {
        self.resolved.get(url)?.get(index).map(String::as_str)
    }

    pub fn resolve_export(&self, url: &str, name: &str, set: &mut Vec<(String, String)>) -> Resolution {
        let Some(info) = self.infos.get(url) else {
            return Resolution::NotFound;
        };
        if set.iter().any(|(m, n)| m == url && n == name) {
            return Resolution::NotFound;
        }
        set.push((url.to_string(), name.to_string()));
        if let Some((_, local)) = info.locals.iter().find(|(exported, _)| exported == name) {
            return Resolution::Found(Resolved { module: url.to_string(), binding: Binding::Name(local.clone()) });
        }
        if let Some((_, request, imported)) = info.indirect.iter().find(|(exported, _, _)| exported == name) {
            let Some(target) = self.request(url, *request) else {
                return Resolution::NotFound;
            };
            return match imported {
                None if info.deferred_names.iter().any(|n| n == name) => Resolution::Found(Resolved { module: target.to_string(), binding: Binding::DeferredNamespace }),
                None => Resolution::Found(Resolved { module: target.to_string(), binding: Binding::Namespace }),
                Some(imported) => self.resolve_export(target, imported, set),
            };
        }
        if name == "default" {
            return Resolution::NotFound;
        }
        let mut star: Option<Resolved> = None;
        for request in &info.stars {
            let Some(target) = self.request(url, *request) else { continue };
            match self.resolve_export(target, name, set) {
                Resolution::Ambiguous => return Resolution::Ambiguous,
                Resolution::NotFound => {}
                Resolution::Found(found) => match &star {
                    None => star = Some(found),
                    Some(existing) if *existing == found => {}
                    Some(_) => return Resolution::Ambiguous,
                },
            }
        }
        star.map_or(Resolution::NotFound, Resolution::Found)
    }

    fn exported_names(&self, url: &str, visited: &mut Vec<String>) -> Vec<String> {
        let Some(info) = self.infos.get(url) else {
            return Vec::new();
        };
        if visited.iter().any(|v| v == url) {
            return Vec::new();
        }
        visited.push(url.to_string());
        let mut names: Vec<String> = info.locals.iter().map(|(n, _)| n.clone()).chain(info.indirect.iter().map(|(n, _, _)| n.clone())).collect();
        for request in &info.stars {
            let Some(target) = self.request(url, *request) else { continue };
            for name in self.exported_names(target, visited) {
                if name != "default" && !names.contains(&name) {
                    names.push(name);
                }
            }
        }
        names
    }

    /// The namespace's entries: each exported name that resolves, in code unit order.
    pub fn namespace(&self, url: &str) -> Vec<(String, Resolved)> {
        let mut out: Vec<(String, Resolved)> = self
            .exported_names(url, &mut Vec::new())
            .into_iter()
            .filter_map(|name| match self.resolve_export(url, &name, &mut Vec::new()) {
                Resolution::Found(found) => Some((name, found)),
                _ => None,
            })
            .collect();
        out.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
        out
    }

    /// The first import or re-export of `url` that cannot be resolved.
    pub fn check(&self, url: &str) -> Result<(), String> {
        let Some(info) = self.infos.get(url) else {
            return Ok(());
        };
        let check = |request: usize, name: &str| -> Result<(), String> {
            let Some(target) = self.request(url, request) else {
                return Ok(());
            };
            match self.resolve_export(target, name, &mut Vec::new()) {
                Resolution::Found(_) => Ok(()),
                Resolution::NotFound => Err(format!("the requested module '{}' does not provide an export named '{name}'", info.requested[request])),
                Resolution::Ambiguous => Err(format!("the export '{name}' of '{}' is ambiguous", info.requested[request])),
            }
        };
        for (_, request, imported) in &info.indirect {
            if let Some(name) = imported {
                check(*request, name)?;
            }
        }
        for (request, imported) in &info.imports {
            if let Some(name) = imported {
                check(*request, name)?;
            }
        }
        Ok(())
    }
}
