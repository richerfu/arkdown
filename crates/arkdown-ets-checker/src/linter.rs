//! Built-in ArkTS 1.1 linter rule registry and skip policy.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

/// Metadata for one built-in ArkTS 1.1 linter rule enforced by `tsrs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArktsLinterRuleInfo {
    pub name: &'static str,
    pub description: &'static str,
}

/// Complete list of built-in ArkTS 1.1 linter rules emitted by `tsrs`.
pub const ARKTS_LINTER_RULES: &[ArktsLinterRuleInfo] = &[
    ArktsLinterRuleInfo {
        name: "arkts-no-any-unknown",
        description: "Use explicit types instead of \"any\", \"unknown\"",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-symbol",
        description: "\"Symbol()\" API is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-untyped-obj-literals",
        description: "Object literal must correspond to some explicitly declared class or interface",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-noninferrable-arr-literals",
        description: "Array literals must contain elements of only inferrable types",
    },
    ArktsLinterRuleInfo {
        name: "arkts-identifiers-as-prop-names",
        description: "Objects with property names that are not identifiers are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-type-query",
        description: "\"typeof\" operator is allowed only in expression contexts",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-is",
        description: "Type guarding is supported with \"instanceof\" and \"as\"",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-destruct-params",
        description: "Destructuring parameter declarations are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-generators",
        description: "Generator functions are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-decl-merging",
        description: "Declaration merging is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-enum-merging",
        description: "\"enum\" declaration merging is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-extends-only-class",
        description: "Interfaces cannot extend classes",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-indexed-signatures",
        description: "Indexed signatures are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-with",
        description: "\"with\" statement is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-limited-throw",
        description: "\"throw\" statements cannot accept values of arbitrary types",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-aliases-by-index",
        description: "Indexed access types are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-for-in",
        description: "\"for .. in\" is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-in",
        description: "\"in\" operator is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-func-expressions",
        description: "Use arrow functions instead of function expressions",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-intersection-types",
        description: "Use inheritance instead of intersection types",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-obj-literals-as-types",
        description: "Object literals cannot be used as type declarations",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-comma-outside-loops",
        description: "The comma operator \",\" is supported only in \"for\" loops",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-implicit-return-types",
        description: "Function return type inference is limited",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-class-literals",
        description: "Class literals are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-destruct-assignment",
        description: "Destructuring assignment is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-destruct-decls",
        description: "Destructuring variable declarations are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-var",
        description: "Use \"let\" instead of \"var\"",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-types-in-catch",
        description: "Type annotation in catch clause is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-delete",
        description: "\"delete\" operator is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-unique-names",
        description: "Use unique names for types and namespaces.",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-polymorphic-unops",
        description: "Unary operators \"+\", \"-\" and \"~\" work only on numbers",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ctor-signatures-type",
        description: "Use \"class\" instead of a type with constructor signature",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ctor-signatures-iface",
        description: "Construct signatures are not supported in interfaces",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ctor-signatures-funcs",
        description: "Constructor function type is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-call-signatures",
        description: "Use \"class\" instead of a type with call signature",
    },
    ArktsLinterRuleInfo {
        name: "arkts-as-casts",
        description: "Only \"as T\" syntax is supported for type casts",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-private-identifiers",
        description: "Private \"#\" identifiers are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-nested-funcs",
        description: "Nested functions are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-conditional-types",
        description: "Conditional types are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-mapped-types",
        description: "Mapped type expression is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ns-as-obj",
        description: "Namespaces cannot be used as objects",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-classes-as-obj",
        description: "Classes cannot be used as objects",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ns-statements",
        description: "Non-declaration statements in namespaces are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-standalone-this",
        description: "Using \"this\" inside stand-alone functions is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-props-by-index",
        description: "Indexed access is not supported for fields",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-jsx",
        description: "JSX expressions are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-enum-mixed-types",
        description: "Enumeration members can be initialized only with compile time expressions of the same type",
    },
    ArktsLinterRuleInfo {
        name: "arkts-implements-only-iface",
        description: "Classes cannot be specified in \"implements\" clause",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-method-reassignment",
        description: "Reassigning object methods is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-multiple-static-blocks",
        description: "Only one static block is supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-typing-with-this",
        description: "Type notation using \"this\" is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-extend-same-prop",
        description: "Interface can not extend interfaces with the same method",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-structural-typing",
        description: "Structural typing is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-export-assignment",
        description: "\"export = ...\" assignment is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-require",
        description: "\"require\" and \"import\" assignment are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-inferred-generic-params",
        description: "Type inference in case of generic function calls is limited",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ctor-prop-decls",
        description: "Declaring fields in \"constructor\" is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-instanceof-ref-types",
        description: "\"instanceof\" operator is partially supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ambient-decls",
        description: "Ambient module declaration is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-module-wildcards",
        description: "Wildcards in module names are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-umd",
        description: "Universal module definitions (UMD) are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-new-target",
        description: "\"new.target\" is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-definite-assignment",
        description: "Definite assignment assertions are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-prototype-assignment",
        description: "Prototype assignment is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-globalthis",
        description: "\"globalThis\" is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-utility-types",
        description: "Some of utility types are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-func-props",
        description: "Declaring properties on functions is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-func-apply-call",
        description: "'Function.apply', 'Function.call' are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-func-bind",
        description: "'Function.bind' is not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-as-const",
        description: "\"as const\" assertions are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-import-assertions",
        description: "Import assertions are not supported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-spread",
        description: "It is possible to spread only arrays or classes derived from arrays into the rest parameter or array literals",
    },
    ArktsLinterRuleInfo {
        name: "arkts-limited-stdlib",
        description: "Usage of standard library is restricted",
    },
    ArktsLinterRuleInfo {
        name: "arkts-strict-typing-required",
        description: "Switching off type checks with in-place comments is not allowed",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-misplaced-imports",
        description: "\"import\" statements after other statements are not allowed",
    },
    ArktsLinterRuleInfo {
        name: "arkts-limited-esobj",
        description: "Usage of 'ESObject' type is restricted",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-class-inheritance",
        description: "The inheritance for \"Sendable\" classes is limited",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-prop-types",
        description: "Properties in \"Sendable\" classes and interfaces must have a Sendable data type",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-definite-assignment",
        description: "Definite assignment assertion is not allowed in \"Sendable\" classes",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-generic-types",
        description: "Type arguments of generic \"Sendable\" type must be a \"Sendable\" data type",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-imported-variables",
        description: "Only imported variables can be captured by \"Sendable\" class",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-class-decorator",
        description: "Only \"@Sendable\" decorator can be used on \"Sendable\" class",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-obj-init",
        description: "Objects of \"Sendable\" type can not be initialized using object literal or array literal",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-computed-prop-name",
        description: "Computed property names are not allowed in \"Sendable\" classes and interfaces",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-as-expr",
        description: "Casting \"Non-sendable\" data to \"Sendable\" type is not allowed",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-side-effects-imports",
        description: "Importing a module for side-effects only is not supported in shared module",
    },
    ArktsLinterRuleInfo {
        name: "arkts-shared-module-exports",
        description: "Only \"Sendable\" entities can be exported in shared module",
    },
    ArktsLinterRuleInfo {
        name: "arkts-shared-module-no-wildcard-export",
        description: "\"export * from ...\" is not allowed in shared module",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ts-import-ets",
        description: "Only \"Sendable\" classes and \"Sendable\" interfaces are allowed for importing from ets into ts file",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ts-sendable-type-inheritance",
        description: "In ts files, \"Sendable\" types cannot be used in implements and extends clauses",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-dts-sendable-type-export",
        description: "In sdk ts files, \"Sendable\" class and \"Sendable\" interface can not be exported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ts-re-export-ets",
        description: "In ts files, entities from ets files can not be re-exported",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-namespace-import-in-ts-import-ets",
        description: "Namespace import is not allowed for importing from ets to ts file",
    },
    ArktsLinterRuleInfo {
        name: "artkts-no-side-effect-import-in-ts-import-ets",
        description: "Side effect import is not allowed for importing from ets to ts file",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-explicit-field-type",
        description: "Field in sendable class must have type annotation",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-function-imported-variables",
        description: "Only imported variables can be captured by \"Sendable\" function",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-function-decorator",
        description: "Only \"@Sendable\" decorator can be used on \"Sendable\" function",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-typealias-decorator",
        description: "Only \"@Sendable\" decorator can be used on \"Sendable\" typeAlias",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-typeAlias-declaration",
        description: "Only \"FunctionType\" can declare \"Sendable\" typeAlias",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-function-assignment",
        description: "Only \"Sendable\" function or \"Sendable\" typeAlias object can be assigned to \"Sendable\" typeAlias",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-function-overload-decorator",
        description: "When declaring \"@Sendable\" overloaded function, needs to add \"@Sendable\" decorator on each function",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-function-property",
        description: "The property of \"Sendable\" function is limited",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-function-as-expr",
        description: "Casting \"Non-sendable\" function to \"Sendable\" typeAlias is not allowed",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-decorator-limited",
        description: "The \"@Sendable\" decorator can only be used on \"class\", \"function\" and \"typeAlias\"",
    },
    ArktsLinterRuleInfo {
        name: "arkts-sendable-beta-compatible",
        description: "Sendable functions and sendable typealias are not available when compatibleSdkVersionStage is lowering than beta3 of API12",
    },
    ArktsLinterRuleInfo {
        name: "arkts-taskpool-concurrent-function-args",
        description: "The function passed to taskpool must be an ordinary function decorated with \"@Concurrent\"",
    },
    ArktsLinterRuleInfo {
        name: "arkts-no-ambiguity-obj-literal",
        description: "The object literal is ambiguity, the type of 1.2 cannot exist",
    },
];

/// Policy for skipping built-in ArkTS linter diagnostics during builds.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SkipLinter {
    /// Run all built-in ArkTS linter rules (default).
    #[default]
    None,
    /// Disable all built-in ArkTS linter checks.
    All,
    /// Disable only the specified canonical ArkTS linter rule names.
    Rules(BTreeSet<String>),
}

impl SkipLinter {
    /// Resolve a user-supplied rule name to its canonical built-in linter rule name.
    pub fn canonical_rule_name(rule: &str) -> Option<&'static str> {
        let trimmed = rule.trim();
        if trimmed.is_empty() {
            return None;
        }
        // OpenHarmony's upstream rule ID contains the `artkts-` typo; accept
        // the `arkts-` spelling as an alias so users are not surprised by it.
        if trimmed.eq_ignore_ascii_case("arkts-no-side-effect-import-in-ts-import-ets") {
            return Some("artkts-no-side-effect-import-in-ts-import-ets");
        }
        ARKTS_LINTER_RULES
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(trimmed))
            .map(|entry| entry.name)
    }

    /// Parse and validate one or more rule names (each entry may be comma-separated).
    pub fn parse_rules<I, S>(rules: I) -> Result<Self, String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut parsed = BTreeSet::new();
        for entry in rules {
            for token in entry.as_ref().split(',') {
                let trimmed = token.trim();
                if trimmed.is_empty() {
                    return Err(
                        "ARKDOWN_INVALID_SKIP_LINTER: --skip-linter rule name cannot be empty"
                            .to_string(),
                    );
                }
                let canonical = Self::canonical_rule_name(trimmed).ok_or_else(|| {
                    format!(
                        "ARKDOWN_INVALID_SKIP_LINTER: unknown ArkTS linter rule '{trimmed}'; run 'arkdown build --help' to view all supported rules"
                    )
                })?;
                parsed.insert(canonical.to_string());
            }
        }
        if parsed.is_empty() {
            Ok(Self::None)
        } else {
            Ok(Self::Rules(parsed))
        }
    }

    /// Return `true` when any built-in ArkTS linter rule is skipped.
    pub fn is_active(&self) -> bool {
        !matches!(self, Self::None)
    }

    /// Return `true` when all built-in ArkTS linter checks are disabled.
    pub fn skips_all(&self) -> bool {
        matches!(self, Self::All)
    }

    /// Return `true` when every rule skipped by `self` is also skipped by `other`.
    pub fn is_subset_of(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::None, _) | (_, Self::All) => true,
            (Self::Rules(left), Self::Rules(right)) => left.is_subset(right),
            _ => false,
        }
    }

    /// Extract the canonical built-in ArkTS linter rule name from a diagnostic message.
    pub fn extract_rule_name(message: &str) -> Option<&'static str> {
        let trimmed = message.trim_end();
        let inner = trimmed.strip_suffix(')')?;
        let open = inner.rfind('(')?;
        Self::canonical_rule_name(&inner[open + 1..])
    }

    /// Return `true` when a linter diagnostic message matches this skip policy.
    pub fn skips_diagnostic(&self, message: &str) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Rules(rules) => {
                Self::extract_rule_name(message).is_some_and(|rule| rules.contains(rule))
            }
        }
    }
}
