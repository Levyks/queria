//! `#[queries]`: finds the closures given to query methods and rewrites them.

use std::collections::HashMap;

use proc_macro2::TokenStream;
use quote::{ToTokens, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit_mut::{self, VisitMut};
use syn::{
    BinOp, Block, Error, Expr, ExprClosure, ExprMethodCall, FnArg, Ident, ImplItemFn, Item, ItemFn,
    ItemMod, Local, Macro, Pat, Path, Result, ReturnType, Signature, Stmt, Token, Type,
    parse_quote, parse_quote_spanned, spanned::Spanned,
};

use crate::row::{Named, Source};

/// Methods whose closures describe SQL. Some also exist on iterators; there the operators
/// fall back to their normal meaning.
const METHODS: &[&str] = &[
    "filter",
    "having",
    "select",
    "order_by",
    "order_by_desc",
    "join",
    "left_join",
    "group_by",
    "any",
    "count_where",
    "count_distinct",
    "min",
    "max",
    "sum",
    "avg",
    "first",
    "with_many",
    "update",
    "update_one",
];

pub fn expand(input: TokenStream) -> Result<TokenStream> {
    let rt = crate::adapter::runtime()?;
    let mut item: Item = syn::parse2(input)?;
    let mut queries = Queries::empty(rt);
    queries.learn(&item);
    let mut templates = Vec::new();
    if let Item::Mod(module) = &mut item {
        take_templates(module, &mut templates);
    }
    queries.visit_item_mut(&mut item);
    let structs = queries.structs(templates);
    let errors = queries.errors.iter().map(Error::to_compile_error);
    let generated = quote!(#structs #(#errors)*);
    match &mut item {
        Item::Mod(ItemMod { content: Some((_, items)), .. }) => {
            items.push(Item::Verbatim(generated));
            Ok(item.into_token_stream())
        }
        Item::Mod(module) => {
            Err(Error::new(module.span(), "`#[queries]` needs the module's contents in this file"))
        }
        Item::Fn(_) | Item::Impl(_) => Ok(quote!(#item #generated)),
        other => {
            Err(Error::new(other.span(), "`#[queries]` goes on a module, a function or an `impl`"))
        }
    }
}

/// `#[derive(Serialize)] struct Summary;` adds attributes to a generated struct. Removes
/// the ones that `row!` completes; other unit structs are put back by `structs`.
fn take_templates(module: &mut ItemMod, templates: &mut Vec<syn::ItemStruct>) {
    if let Some((_, items)) = &mut module.content {
        items.retain(|item| match item {
            Item::Struct(s) if matches!(s.fields, syn::Fields::Unit) => {
                templates.push(s.clone());
                false
            }
            _ => true,
        });
    }
}

pub struct Queries {
    pub rt: TokenStream,
    /// What functions in this module that return a `Query` select from.
    functions: HashMap<String, Vec<Source>>,
    /// Local variables that hold queries, and closure parameters.
    pub variables: HashMap<String, Vec<Source>>,
    pub named: Vec<Named>,
    errors: Vec<Error>,
}

impl Queries {
    pub fn empty(rt: TokenStream) -> Self {
        Queries {
            rt,
            functions: HashMap::new(),
            variables: HashMap::new(),
            named: Vec::new(),
            errors: Vec::new(),
        }
    }

    fn learn(&mut self, item: &Item) {
        match item {
            Item::Mod(ItemMod { content: Some((_, items)), .. }) => {
                items.iter().for_each(|item| self.learn(item));
            }
            Item::Fn(f) => {
                if let ReturnType::Type(_, ty) = &f.sig.output
                    && let Some(sources) = query_type(ty)
                {
                    self.functions.insert(f.sig.ident.to_string(), sources);
                }
            }
            _ => {}
        }
    }

    /// The tables a query expression is about.
    pub fn sources(&self, expr: &Expr) -> Vec<Source> {
        match expr {
            Expr::Call(call) => {
                let Expr::Path(function) = &*call.func else {
                    return Vec::new();
                };
                let known = function.path.get_ident().map(ToString::to_string);
                match known.and_then(|name| self.functions.get(&name)) {
                    Some(sources) => sources.clone(),
                    None if call.args.is_empty() => vec![Source::table(function.path.clone())],
                    None => Vec::new(),
                }
            }
            Expr::Path(path) => path
                .path
                .get_ident()
                .and_then(|name| self.variables.get(&name.to_string()).cloned())
                .unwrap_or_default(),
            Expr::Paren(inner) => self.sources(&inner.expr),
            Expr::Reference(inner) => self.sources(&inner.expr),
            Expr::If(e) => tail(&e.then_branch).map(|e| self.sources(e)).unwrap_or_default(),
            Expr::Block(e) => tail(&e.block).map(|e| self.sources(e)).unwrap_or_default(),
            Expr::Match(e) => e.arms.first().map(|a| self.sources(&a.body)).unwrap_or_default(),
            Expr::MethodCall(call) => self.after(call),
            _ => Vec::new(),
        }
    }

    /// What the next lambda in a chain receives.
    fn after(&self, call: &ExprMethodCall) -> Vec<Source> {
        let mut sources = self.sources(&call.receiver);
        let method = call.method.to_string();
        match method.as_str() {
            "join" | "left_join" => {
                let other = call.args.first().and_then(|e| self.sources(e).into_iter().next());
                if let Some(other) = other {
                    let left = method == "left_join";
                    sources.push(if left { Source::Nullable(Box::new(other)) } else { other });
                }
                sources
            }
            "group_by" => match call.args.first() {
                Some(Expr::Closure(key)) => {
                    let names = bindings(&key.inputs);
                    let key = Box::new((*key.body).clone());
                    vec![Source::Group { key, names, rows: sources }]
                }
                _ => Vec::new(),
            },
            "totals" => vec![Source::Totals(sources)],
            _ if call.args.is_empty() && sources.len() == 1 && !is_query_method(&method) => {
                // `m.changes()` or `c.meter()`, where `m` and `c` are closure parameters.
                vec![Source::Link { from: Box::new(sources.remove(0)), name: call.method.clone() }]
            }
            _ => sources,
        }
    }

    fn structs(&mut self, templates: Vec<syn::ItemStruct>) -> TokenStream {
        let mut out = TokenStream::new();
        let mut done: Vec<&Named> = Vec::new();
        for named in &self.named {
            match done.iter().find(|d| d.name == named.name) {
                None => {
                    let template = templates.iter().find(|t| t.ident == named.name);
                    out.extend(named.definition(template));
                    done.push(named);
                }
                Some(first) if !first.same_fields(named) => {
                    let message = format!("`{}` has different fields in another query", named.name);
                    self.errors.push(Error::new(named.name.span(), message));
                }
                Some(_) => {}
            }
        }
        for template in templates {
            if !done.iter().any(|d| d.name == template.ident) {
                out.extend(template.to_token_stream());
            }
        }
        out
    }

    /// A closure given to a query method.
    fn closure(&mut self, method: &str, sources: &[Source], closure: &mut ExprClosure) {
        let names = bindings(&closure.inputs);
        let mut shadowed = Vec::new();
        for (i, name) in names.iter().enumerate() {
            let source = sources.get(i).cloned().map_or_else(Vec::new, |s| vec![s]);
            shadowed.push((name.to_string(), self.variables.insert(name.to_string(), source)));
        }
        if method == "update" || method == "update_one" {
            self.assignments(&names, closure);
        }
        self.visit_expr_mut(&mut closure.body);
        if method == "select" {
            self.struct_literals(&mut closure.body);
        }
        Operators { rt: &self.rt }.visit_expr_mut(&mut closure.body);
        for (name, before) in shadowed.into_iter().rev() {
            match before {
                Some(before) => self.variables.insert(name, before),
                None => self.variables.remove(&name),
            };
        }
    }

    /// `|c| { c.state = to; }` becomes a closure that returns the list of changes.
    fn assignments(&self, names: &[Ident], closure: &mut ExprClosure) {
        struct Assignments<'a> {
            rt: &'a TokenStream,
            names: &'a [Ident],
            found: bool,
        }
        impl Assignments<'_> {
            fn is_column(&self, target: &Expr) -> bool {
                let Expr::Field(field) = target else {
                    return false;
                };
                let Expr::Path(base) = &*field.base else {
                    return false;
                };
                base.path.get_ident().is_some_and(|name| self.names.contains(name))
            }
        }
        impl VisitMut for Assignments<'_> {
            fn visit_expr_closure_mut(&mut self, _: &mut ExprClosure) {}
            fn visit_expr_mut(&mut self, expr: &mut Expr) {
                visit_mut::visit_expr_mut(self, expr);
                let (column, value, span) = match &*expr {
                    Expr::Assign(a) if self.is_column(&a.left) => {
                        (&a.left, a.right.to_token_stream(), a.eq_token.span())
                    }
                    Expr::Binary(b) if self.is_column(&b.left) => {
                        let (left, right) = (&b.left, &b.right);
                        let value = match b.op {
                            BinOp::AddAssign(_) => quote!(#left + (#right)),
                            BinOp::SubAssign(_) => quote!(#left - (#right)),
                            BinOp::MulAssign(_) => quote!(#left * (#right)),
                            _ => return,
                        };
                        (&b.left, value, b.op.span())
                    }
                    _ => return,
                };
                self.found = true;
                let set = crate::insert::assign(self.rt, &quote!(#column), &value, span);
                *expr = parse_quote!(__changes.push(#set));
            }
        }
        let mut assignments = Assignments { rt: &self.rt, names, found: false };
        assignments.visit_expr_mut(&mut closure.body);
        if assignments.found {
            let body = &closure.body;
            closure.body = parse_quote!({
                let mut __changes = ::std::vec::Vec::new();
                #body;
                __changes
            });
        }
    }

    /// `MeterView { id: m.id }` at the end of a `select` builds one per row instead of
    /// one now.
    fn struct_literals(&self, expr: &mut Expr) {
        match expr {
            Expr::Block(block) => {
                if let Some(Stmt::Expr(last, None)) = block.block.stmts.last_mut() {
                    self.struct_literals(last);
                }
            }
            Expr::Struct(literal) if literal.rest.is_none() => {
                let path = &literal.path;
                let members: Vec<_> = literal.fields.iter().map(|f| f.member.clone()).collect();
                let mut values: Vec<_> = literal.fields.iter().map(|f| f.expr.clone()).collect();
                values.iter_mut().for_each(|value| self.struct_literals(value));
                *expr = crate::row::mapped(
                    &self.rt,
                    values,
                    |names| quote!(#path { #(#members: #names),* }),
                );
            }
            _ => {}
        }
    }

    fn function(&mut self, signature: &Signature, block: &mut Block) {
        self.variables.clear();
        for input in &signature.inputs {
            if let FnArg::Typed(input) = input
                && let (Pat::Ident(name), Some(sources)) = (&*input.pat, query_type(&input.ty))
            {
                self.variables.insert(name.ident.to_string(), sources);
            }
        }
        self.visit_block_mut(block);
        if returns_condition(&signature.output) {
            Operators { rt: &self.rt }.visit_block_mut(block);
        }
    }
}

fn returns_condition(output: &ReturnType) -> bool {
    match output {
        ReturnType::Type(_, ty) => match &**ty {
            Type::Path(p) => p.path.segments.last().is_some_and(|s| s.ident == "Cond"),
            _ => false,
        },
        ReturnType::Default => false,
    }
}

impl VisitMut for Queries {
    fn visit_item_fn_mut(&mut self, function: &mut ItemFn) {
        self.function(&function.sig, &mut function.block);
    }

    fn visit_impl_item_fn_mut(&mut self, function: &mut ImplItemFn) {
        self.function(&function.sig, &mut function.block);
    }

    fn visit_expr_closure_mut(&mut self, closure: &mut ExprClosure) {
        visit_mut::visit_expr_closure_mut(self, closure);
        if returns_condition(&closure.output) {
            Operators { rt: &self.rt }.visit_expr_mut(&mut closure.body);
        }
    }

    fn visit_local_mut(&mut self, local: &mut Local) {
        let sources = local.init.as_ref().map(|init| self.sources(&init.expr));
        visit_mut::visit_local_mut(self, local);
        let mut pat = &local.pat;
        if let Pat::Type(typed) = pat {
            pat = &typed.pat;
        }
        if let (Pat::Ident(name), Some(sources)) = (pat, sources) {
            self.variables.insert(name.ident.to_string(), sources);
        }
    }

    fn visit_expr_method_call_mut(&mut self, call: &mut ExprMethodCall) {
        let method = call.method.to_string();
        if !METHODS.contains(&method.as_str()) {
            return visit_mut::visit_expr_method_call_mut(self, call);
        }
        let mut sources = self.sources(&call.receiver);
        if method == "join" || method == "left_join" {
            // `on` receives everything so far and the new table, both present.
            let mut after = self.after(call);
            if let Some(Source::Nullable(table)) = after.last().cloned() {
                after.pop();
                after.push(*table);
            }
            sources = after;
        }
        self.visit_expr_mut(&mut call.receiver);
        for argument in &mut call.args {
            match argument {
                Expr::Closure(closure) => self.closure(&method, &sources, closure),
                other => self.visit_expr_mut(other),
            }
        }
    }

    /// Queries inside `assert_eq!`, `vec!` and other macros that take expressions.
    fn visit_macro_mut(&mut self, call: &mut Macro) {
        let parse = Punctuated::<Expr, Token![,]>::parse_terminated;
        if let Ok(mut arguments) = parse.parse2(call.tokens.clone()) {
            arguments.iter_mut().for_each(|argument| self.visit_expr_mut(argument));
            call.tokens = arguments.into_token_stream();
        }
    }

    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        if let Expr::Macro(call) = expr
            && call.mac.path.is_ident("row")
        {
            *expr = self.row(&call.mac).unwrap_or_else(|error| {
                let error = error.to_compile_error();
                parse_quote!(#error)
            });
            return;
        }
        visit_mut::visit_expr_mut(self, expr);
    }
}

fn is_query_method(name: &str) -> bool {
    matches!(
        name,
        "clone" | "everything" | "distinct" | "totals" | "for_update" | "as_query" | "exist"
    )
}

fn tail(block: &Block) -> Option<&Expr> {
    match block.stmts.last() {
        Some(Stmt::Expr(expr, None)) => Some(expr),
        _ => None,
    }
}

/// `Query<Meters>` or `Query<(Changes, Meters)>`.
fn query_type(ty: &Type) -> Option<Vec<Source>> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last().filter(|s| s.ident == "Query")?;
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    let Some(syn::GenericArgument::Type(of)) = args.args.first() else {
        return None;
    };
    let table = |ty: &Type| -> Option<Source> {
        let Type::Path(path) = ty else { return None };
        let mut path: Path = path.path.clone();
        let last = path.segments.last_mut()?;
        // `Meters` and its module of types, `meters`, have the same name in another style.
        let name = last.ident.to_string();
        let (name, nullable) = match name.strip_suffix("Opt") {
            Some(name) => (name.to_owned(), true),
            None => (name, false),
        };
        last.ident = Ident::new(&crate::derive::separate(&name, '_'), last.ident.span());
        let table = Source::table(path);
        Some(if nullable { Source::Nullable(Box::new(table)) } else { table })
    };
    match of {
        Type::Tuple(tuple) => tuple.elems.iter().map(table).collect(),
        one => Some(vec![table(one)?]),
    }
}

/// The names in `|m|`, `|(c, m)|` or `|(c, m), b|`, in the order of the tables.
pub fn bindings<'a>(pats: impl IntoIterator<Item = &'a Pat>) -> Vec<Ident> {
    fn names(pat: &Pat, out: &mut Vec<Ident>) {
        match pat {
            Pat::Ident(name) => out.push(name.ident.clone()),
            Pat::Type(typed) => names(&typed.pat, out),
            Pat::Paren(inner) => names(&inner.pat, out),
            Pat::Tuple(tuple) => tuple.elems.iter().for_each(|p| names(p, out)),
            // Keeps the positions of the others.
            _ => out.push(Ident::new("_ignored", pat.span())),
        }
    }
    let mut out = Vec::new();
    pats.into_iter().for_each(|pat| names(pat, &mut out));
    out
}

/// Turns operators into methods that columns implement as SQL and other values as usual.
struct Operators<'a> {
    rt: &'a TokenStream,
}

impl VisitMut for Operators<'_> {
    // Conditions of ordinary control flow stay ordinary, which also keeps `if let` chains.
    fn visit_expr_if_mut(&mut self, expr: &mut syn::ExprIf) {
        self.visit_block_mut(&mut expr.then_branch);
        if let Some((_, other)) = &mut expr.else_branch {
            self.visit_expr_mut(other);
        }
    }

    fn visit_expr_while_mut(&mut self, expr: &mut syn::ExprWhile) {
        self.visit_block_mut(&mut expr.body);
    }

    fn visit_arm_mut(&mut self, arm: &mut syn::Arm) {
        self.visit_expr_mut(&mut arm.body);
    }

    fn visit_expr_mut(&mut self, expr: &mut Expr) {
        visit_mut::visit_expr_mut(self, expr);
        let Expr::Binary(binary) = expr else { return };
        let (mut left, mut right) = (&binary.left, &binary.right);
        let mut method = match binary.op {
            BinOp::Eq(_) => "q_eq",
            BinOp::Ne(_) => "q_ne",
            BinOp::Lt(_) => "q_lt",
            BinOp::Le(_) => "q_le",
            BinOp::Gt(_) => "q_gt",
            BinOp::Ge(_) => "q_ge",
            BinOp::And(_) => "q_and",
            BinOp::Or(_) => "q_or",
            _ => return,
        };
        let logical = matches!(method, "q_and" | "q_or");
        // `3 == m.phases`: the column has the methods, not the literal.
        if !logical && is_literal(left) && !is_literal(right) {
            std::mem::swap(&mut left, &mut right);
            method = match method {
                "q_lt" => "q_gt",
                "q_le" => "q_ge",
                "q_gt" => "q_lt",
                "q_ge" => "q_le",
                same => same,
            };
        }
        // Parentheses around a whole argument would be a warning.
        while let Expr::Paren(inner) = &**right {
            right = &inner.expr;
        }
        let (rt, span) = (self.rt, binary.op.span());
        let method = Ident::new(method, span);
        *expr = if logical {
            parse_quote_spanned! {span=> {
                #[allow(unused_imports)]
                use #rt::PlainBool as _;
                (#left).#method(|| #right)
            }}
        } else {
            parse_quote_spanned! {span=> {
                #[allow(unused_imports)]
                use #rt::Plain as _;
                (#left).#method(&(#right))
            }}
        };
    }
}

fn is_literal(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(_) => true,
        Expr::Unary(unary) => is_literal(&unary.expr),
        Expr::Paren(inner) => is_literal(&inner.expr),
        _ => false,
    }
}
