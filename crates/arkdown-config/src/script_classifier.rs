//! OXC AST fast-path classifier for Hvigor configuration scripts.
//!
//! Determines whether a project can resolve configuration purely in Rust
//! (zero Node.js process overhead) or requires dynamic evaluation in the
//! embedded Node.js Hvigor configuration host.
//!
//! Allocator discipline: each parse allocates a transient
//! [`oxc_allocator::Allocator`] on the stack and drops it before returning.
//! No AST nodes are retained beyond classification.

use std::path::Path;

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    AssignmentOperator, AssignmentTarget, BindingPattern, Expression, ImportDeclarationSpecifier,
    ObjectPropertyKind, PropertyKind, Statement, VariableDeclarationKind,
};
use oxc_parser::Parser;
use oxc_span::SourceType;
use serde::{Deserialize, Serialize};

use crate::project_model::RawProjectSnapshot;

/// Evaluation path chosen for one project configuration load.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum HvigorEvaluationMode {
    /// Every present `hvigorfile.*` is pure default boilerplate and no
    /// `hvigorconfig.*` exists. Resolved in Rust with zero Node.js spawns.
    FastPath,
    /// Requires executing the Hvigor configuration lifecycle in Node.js.
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HvigorScriptRole {
    Any,
    Root,
    Module { has_module_json: bool },
}

impl HvigorScriptRole {
    fn allows_system_task(self, name: &str) -> bool {
        match self {
            Self::Any => matches!(name, "appTasks" | "hapTasks" | "hspTasks" | "harTasks"),
            Self::Root => name == "appTasks",
            Self::Module {
                has_module_json: true,
            } => matches!(name, "hapTasks" | "hspTasks" | "harTasks"),
            Self::Module {
                has_module_json: false,
            } => name == "hapTasks",
        }
    }
}

/// Pure AST classifier that inspects in-memory Hvigor scripts via OXC.
pub struct HvigorScriptClassifier;

impl HvigorScriptClassifier {
    const OHOS_PLUGIN_PACKAGE: &'static str = "@ohos/hvigor-ohos-plugin";

    /// Classify the entire project snapshot.
    pub fn classify(snapshot: &RawProjectSnapshot) -> HvigorEvaluationMode {
        if !snapshot.hvigorconfig_scripts.is_empty() {
            return HvigorEvaluationMode::Dynamic;
        }
        if let Some((path, source)) = snapshot.root_hvigorfile_script.as_ref() {
            if !Self::is_pure_default_hvigorfile_for_role(path, source, HvigorScriptRole::Root) {
                return HvigorEvaluationMode::Dynamic;
            }
        }
        for module in &snapshot.modules {
            if let Some((path, source)) = module.hvigorfile_script.as_ref() {
                let role = HvigorScriptRole::Module {
                    has_module_json: module.module_json.is_some(),
                };
                if !Self::is_pure_default_hvigorfile_for_role(path, source, role) {
                    return HvigorEvaluationMode::Dynamic;
                }
            }
        }
        HvigorEvaluationMode::FastPath
    }

    /// Return `true` only when `source` is provably a side-effect-free default
    /// `hvigorfile.{ts,js,cjs,mjs}` exporting `{ system, plugins?: [], config?: {} }`
    /// where `system` is one of `appTasks`, `hapTasks`, `hspTasks`, or `harTasks`
    /// imported/required from `@ohos/hvigor-ohos-plugin`.
    pub fn is_pure_default_hvigorfile(path: &Path, source: &str) -> bool {
        Self::is_pure_default_hvigorfile_for_role(path, source, HvigorScriptRole::Any)
    }

    fn is_pure_default_hvigorfile_for_role(
        path: &Path,
        source: &str,
        role: HvigorScriptRole,
    ) -> bool {
        let allocator = Allocator::default();
        let source_type = Self::source_type_for_path(path);
        let parsed = Parser::new(&allocator, source, source_type).parse();
        if parsed.fatal_error || !parsed.diagnostics.is_empty() {
            return false;
        }
        for directive in &parsed.program.directives {
            if directive.directive.as_str() != "use strict" {
                return false;
            }
        }

        let mut bound_system_idents: Vec<&str> = Vec::new();
        let mut default_export_count = 0usize;

        for stmt in &parsed.program.body {
            match stmt {
                Statement::EmptyStatement(_)
                | Statement::TSTypeAliasDeclaration(_)
                | Statement::TSInterfaceDeclaration(_) => {}

                Statement::ImportDeclaration(import_decl) => {
                    if import_decl.import_kind.is_type() {
                        continue;
                    }
                    if import_decl.source.value.as_str() != Some(Self::OHOS_PLUGIN_PACKAGE) {
                        return false;
                    }
                    let Some(specifiers) = import_decl.specifiers.as_ref() else {
                        return false;
                    };
                    if specifiers.is_empty() {
                        return false;
                    }
                    for specifier in specifiers {
                        let ImportDeclarationSpecifier::ImportSpecifier(named) = specifier else {
                            return false;
                        };
                        if named.import_kind.is_type() {
                            continue;
                        }
                        if !role.allows_system_task(named.imported.name().as_str()) {
                            return false;
                        }
                        bound_system_idents.push(named.local.name.as_str());
                    }
                }

                Statement::VariableDeclaration(var_decl) => {
                    if !matches!(
                        var_decl.kind,
                        VariableDeclarationKind::Const | VariableDeclarationKind::Let
                    ) || var_decl.declarations.is_empty()
                    {
                        return false;
                    }
                    for declarator in &var_decl.declarations {
                        let Some(init) = declarator.init.as_ref() else {
                            return false;
                        };
                        if !Self::collect_require_system_bindings(
                            &declarator.id,
                            init,
                            role,
                            &mut bound_system_idents,
                        ) {
                            return false;
                        }
                    }
                }

                Statement::ExportDefaultDeclaration(export_default) => {
                    default_export_count += 1;
                    if default_export_count > 1 {
                        return false;
                    }
                    let Some(expr) = export_default.declaration.as_expression() else {
                        return false;
                    };
                    if !Self::is_pure_export_object(expr, &bound_system_idents) {
                        return false;
                    }
                }

                Statement::ExpressionStatement(expr_stmt) => {
                    let Expression::AssignmentExpression(assign) =
                        Self::unwrap_expression(&expr_stmt.expression)
                    else {
                        return false;
                    };
                    if assign.operator != AssignmentOperator::Assign
                        || !Self::is_cjs_default_export_target(&assign.left)
                    {
                        return false;
                    }
                    default_export_count += 1;
                    if default_export_count > 1 {
                        return false;
                    }
                    if !Self::is_pure_export_object(&assign.right, &bound_system_idents) {
                        return false;
                    }
                }

                _ => return false,
            }
        }

        default_export_count == 1
    }

    fn source_type_for_path(path: &Path) -> SourceType {
        match path
            .extension()
            .and_then(|ext| ext.to_str())
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("ts" | "mts" | "cts") => SourceType::ts().with_module(true),
            Some("mjs") => SourceType::mjs(),
            Some("cjs") => SourceType::cjs(),
            _ => SourceType::unambiguous(),
        }
    }

    fn unwrap_expression<'a>(mut expr: &'a Expression<'a>) -> &'a Expression<'a> {
        loop {
            match expr {
                Expression::ParenthesizedExpression(inner) => expr = &inner.expression,
                Expression::TSAsExpression(inner) => expr = &inner.expression,
                Expression::TSSatisfiesExpression(inner) => expr = &inner.expression,
                Expression::TSNonNullExpression(inner) => expr = &inner.expression,
                Expression::TSTypeAssertion(inner) => expr = &inner.expression,
                _ => return expr,
            }
        }
    }

    fn is_ohos_plugin_require(expr: &Expression<'_>) -> bool {
        let Expression::CallExpression(call) = Self::unwrap_expression(expr) else {
            return false;
        };
        if call.optional || call.arguments.len() != 1 {
            return false;
        }
        let Expression::Identifier(callee) = Self::unwrap_expression(&call.callee) else {
            return false;
        };
        if callee.name.as_str() != "require" {
            return false;
        }
        let Some(arg_expr) = call.arguments[0].as_expression() else {
            return false;
        };
        matches!(
            Self::unwrap_expression(arg_expr),
            Expression::StringLiteral(lit) if lit.value.as_str() == Some(Self::OHOS_PLUGIN_PACKAGE)
        )
    }

    fn collect_require_system_bindings<'a>(
        pattern: &'a BindingPattern<'a>,
        init: &'a Expression<'a>,
        role: HvigorScriptRole,
        bound_system_idents: &mut Vec<&'a str>,
    ) -> bool {
        let init = Self::unwrap_expression(init);
        if Self::is_ohos_plugin_require(init) {
            let BindingPattern::ObjectPattern(obj_pat) = pattern else {
                return false;
            };
            if obj_pat.rest.is_some() || obj_pat.properties.is_empty() {
                return false;
            }
            for prop in &obj_pat.properties {
                if prop.key.is_computed() {
                    return false;
                }
                let Some(key_name) = prop.key.static_name() else {
                    return false;
                };
                let Some(key_str) = key_name.as_str() else {
                    return false;
                };
                if !role.allows_system_task(key_str) {
                    return false;
                }
                let BindingPattern::BindingIdentifier(ident) = &prop.value else {
                    return false;
                };
                bound_system_idents.push(ident.name.as_str());
            }
            return true;
        }

        if let Expression::StaticMemberExpression(member) = init {
            if !member.optional
                && Self::is_ohos_plugin_require(&member.object)
                && role.allows_system_task(member.property.name.as_str())
            {
                if let BindingPattern::BindingIdentifier(ident) = pattern {
                    bound_system_idents.push(ident.name.as_str());
                    return true;
                }
            }
        }
        false
    }

    fn is_cjs_default_export_target(target: &AssignmentTarget<'_>) -> bool {
        let AssignmentTarget::StaticMemberExpression(member) = target else {
            return false;
        };
        if member.optional {
            return false;
        }
        let Expression::Identifier(object) = Self::unwrap_expression(&member.object) else {
            return false;
        };
        matches!(
            (object.name.as_str(), member.property.name.as_str()),
            ("module", "exports") | ("exports", "default")
        )
    }

    fn is_pure_export_object(expr: &Expression<'_>, bound_system_idents: &[&str]) -> bool {
        let Expression::ObjectExpression(obj) = Self::unwrap_expression(expr) else {
            return false;
        };
        let mut seen_system = false;
        let mut seen_plugins = false;
        let mut seen_config = false;

        for prop_kind in &obj.properties {
            let ObjectPropertyKind::ObjectProperty(prop) = prop_kind else {
                return false;
            };
            if prop.key.is_computed() || prop.kind != PropertyKind::Init {
                return false;
            }
            let Some(key_name) = prop.key.static_name() else {
                return false;
            };
            let Some(key_str) = key_name.as_str() else {
                return false;
            };
            match key_str {
                "system" => {
                    if seen_system {
                        return false;
                    }
                    let Expression::Identifier(ident) = Self::unwrap_expression(&prop.value) else {
                        return false;
                    };
                    if !bound_system_idents.contains(&ident.name.as_str()) {
                        return false;
                    }
                    seen_system = true;
                }
                "plugins" => {
                    if seen_plugins {
                        return false;
                    }
                    let Expression::ArrayExpression(arr) = Self::unwrap_expression(&prop.value)
                    else {
                        return false;
                    };
                    if !arr.elements.is_empty() {
                        return false;
                    }
                    seen_plugins = true;
                }
                "config" => {
                    if seen_config {
                        return false;
                    }
                    if !Self::is_empty_config_object(&prop.value) {
                        return false;
                    }
                    seen_config = true;
                }
                _ => return false,
            }
        }
        seen_system
    }

    fn is_empty_config_object(expr: &Expression<'_>) -> bool {
        let Expression::ObjectExpression(obj) = Self::unwrap_expression(expr) else {
            return false;
        };
        if obj.properties.is_empty() {
            return true;
        }
        if obj.properties.len() != 1 {
            return false;
        }
        let ObjectPropertyKind::ObjectProperty(prop) = &obj.properties[0] else {
            return false;
        };
        if prop.key.is_computed()
            || prop.kind != PropertyKind::Init
            || prop
                .key
                .static_name()
                .and_then(|n| n.as_str().map(str::to_string))
                .as_deref()
                != Some("ohos")
        {
            return false;
        }
        Self::is_empty_ohos_config_object(&prop.value)
    }

    fn is_empty_ohos_config_object(expr: &Expression<'_>) -> bool {
        let Expression::ObjectExpression(obj) = Self::unwrap_expression(expr) else {
            return false;
        };
        if obj.properties.is_empty() {
            return true;
        }
        if obj.properties.len() != 1 {
            return false;
        }
        let ObjectPropertyKind::ObjectProperty(prop) = &obj.properties[0] else {
            return false;
        };
        if prop.key.is_computed()
            || prop.kind != PropertyKind::Init
            || prop
                .key
                .static_name()
                .and_then(|n| n.as_str().map(str::to_string))
                .as_deref()
                != Some("overrides")
        {
            return false;
        }
        matches!(
            Self::unwrap_expression(&prop.value),
            Expression::ObjectExpression(inner) if inner.properties.is_empty()
        )
    }
}
