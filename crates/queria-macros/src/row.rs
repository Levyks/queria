//! `row!`: a struct made from the expressions that fill it.

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use quote::{ToTokens, format_ident, quote};
use syn::parse::{Parse, ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::{
    BinOp, Error, Expr, ExprField, ExprMethodCall, Ident, ItemStruct, Lit, Macro, Member, Path,
    Result, Token, Type, UnOp, parse_quote, spanned::Spanned, visit_mut::VisitMut,
};

use crate::queries::{Queries, bindings};
use crate::table::{LINK, LINK_KEY, plain};

/// What a closure parameter stands for, as far as the macro can tell.
#[derive(Clone, Debug)]
pub enum Source {
    /// A table, by the path of its function. The module of the same name has the types.
    Table(Path),
    /// A table after `left_join`.
    Nullable(Box<Source>),
    /// `c.meter()` or `m.changes()`.
    Link {
        from: Box<Source>,
        name: Ident,
    },
    Group {
        key: Box<Expr>,
        names: Vec<Ident>,
        rows: Vec<Source>,
    },
    Totals(Vec<Source>),
}

impl Source {
    pub fn table(path: Path) -> Self {
        Source::Table(path)
    }
}

/// A struct that `row!` defines.
pub struct Named {
    pub name: Ident,
    fields: Vec<(Ident, TokenStream)>,
}

impl Named {
    pub fn same_fields(&self, other: &Named) -> bool {
        let text = |n: &Named| {
            n.fields.iter().map(|(name, ty)| format!("{name}:{ty}")).collect::<Vec<_>>()
        };
        text(self) == text(other)
    }

    pub fn definition(&self, template: Option<&ItemStruct>) -> TokenStream {
        let Named { name, fields } = self;
        let fields = fields.iter().map(|(name, ty)| quote!(pub #name: #ty));
        match template {
            Some(ItemStruct { attrs, vis, ident, .. }) => quote! {
                #(#attrs)*
                #vis struct #ident { #(#fields),* }
            },
            None => quote! {
                #[derive(Clone, Debug, PartialEq)]
                pub struct #name { #(#fields),* }
            },
        }
    }
}

/// `m.id`, `total: m.changes().count()` or `next: i64 = m.phases + 1`.
struct Field {
    name: Ident,
    ty: Option<Type>,
    value: Expr,
}

impl Parse for Field {
    fn parse(input: ParseStream) -> Result<Self> {
        let named = input.peek(Ident) && input.peek2(Token![:]) && !input.peek2(Token![::]);
        if named {
            let name = input.parse()?;
            input.parse::<Token![:]>()?;
            let ahead = input.fork();
            let typed =
                ahead.parse::<Type>().is_ok() && ahead.peek(Token![=]) && !ahead.peek(Token![==]);
            let ty = if typed {
                let ty = input.parse()?;
                input.parse::<Token![=]>()?;
                Some(ty)
            } else {
                None
            };
            return Ok(Field { name, ty, value: input.parse()? });
        }
        let value: Expr = input.parse()?;
        match &value {
            Expr::Field(ExprField { member: Member::Named(name), .. }) => {
                Ok(Field { name: name.clone(), ty: None, value })
            }
            _ => Err(Error::new(value.span(), "give this value a name, as in `total: ...`")),
        }
    }
}

/// While typing `m.`, the parser would reject the whole row and the editor would have
/// nothing to complete. A stand-in name keeps it valid.
fn patch(tokens: TokenStream) -> TokenStream {
    let tokens: Vec<TokenTree> = tokens.into_iter().collect();
    let mut out = Vec::with_capacity(tokens.len());
    for (i, token) in tokens.iter().enumerate() {
        out.push(token.clone());
        let dot = matches!(token, TokenTree::Punct(p) if p.as_char() == '.');
        if dot && matches!(tokens.get(i + 1), None | Some(TokenTree::Punct(_))) {
            out.push(TokenTree::Ident(Ident::new("unfinished", token.span())));
        }
    }
    out.into_iter().collect()
}

/// Selects several values and builds something from them.
pub fn mapped(
    rt: &TokenStream,
    values: Vec<Expr>,
    build: impl FnOnce(&[Ident]) -> TokenStream,
) -> Expr {
    let names: Vec<_> = (0..values.len()).map(|i| format_ident!("__{i}")).collect();
    let body = build(&names);
    // `Select` is implemented for tuples of up to 16.
    let nested = |list: Vec<TokenStream>| -> TokenStream {
        let groups = list.chunks(16).map(|group| quote!((#(#group,)*)));
        quote!((#(#groups,)*))
    };
    let selection = nested(values.iter().map(|value| place(value).to_token_stream()).collect());
    let pattern = nested(names.iter().map(ToTokens::to_token_stream).collect());
    parse_quote!(#rt::mapped(#selection, |#pattern| #body))
}

/// `g.key` may not be `Copy`, and must not be moved out of `g` while `g` is still used.
fn place(value: &Expr) -> Expr {
    match value {
        Expr::Field(_) => parse_quote!(::core::clone::Clone::clone(&#value)),
        _ => value.clone(),
    }
}

impl Queries {
    pub fn row(&mut self, call: &Macro) -> Result<Expr> {
        let mut tokens = call.tokens.clone();
        let mut name = None;
        let mut start = tokens.clone().into_iter();
        if let (Some(TokenTree::Ident(ident)), Some(TokenTree::Group(group)), None) =
            (start.next(), start.next(), start.next())
            && group.delimiter() == Delimiter::Brace
        {
            name = Some(ident);
            tokens = group.stream();
        }
        let parse = Punctuated::<Field, Token![,]>::parse_terminated;
        let fields = parse.parse2(patch(tokens))?;
        let mut seen: Vec<&Ident> = Vec::new();
        for Field { name, .. } in &fields {
            if seen.contains(&name) {
                let message = format!("`{name}` is already in this row; rename one of them");
                return Err(Error::new(name.span(), message));
            }
            seen.push(name);
        }

        if let Some(name) = &name {
            let types = fields
                .iter()
                .map(|field| {
                    let ty = match &field.ty {
                        Some(ty) => ty.to_token_stream(),
                        None => self.type_of(&field.value).ok_or_else(|| {
                            let message = format!(
                                "can't tell the type of `{0}`; write it, as in `{0}: i64 = ...`",
                                field.name
                            );
                            Error::new(field.value.span(), message)
                        })?,
                    };
                    Ok((field.name.clone(), ty))
                })
                .collect::<Result<_>>()?;
            self.named.push(Named { name: name.clone(), fields: types });
        }

        let (mut names, mut values) = (Vec::new(), Vec::new());
        for field in fields {
            names.push(field.name);
            let mut value = field.value;
            self.visit_expr_mut(&mut value);
            values.push(value);
        }
        let count = names.len();
        let rt = self.rt.clone();
        Ok(match name {
            Some(name) => mapped(&rt, values, |parts| quote!(#name { #(#names: #parts),* })),
            None => {
                let generics: Vec<_> = (0..count).map(|i| format_ident!("T{i}")).collect();
                let row = mapped(&rt, values, |parts| quote!(Row { #(#names: #parts),* }));
                parse_quote!({
                    #[derive(Clone, Debug, PartialEq)]
                    #[allow(dead_code)]
                    struct Row<#(#generics),*> { #(#names: #generics),* }
                    #row
                })
            }
        })
    }

    fn null(&self, ty: TokenStream) -> TokenStream {
        let rt = &self.rt;
        quote!(<#ty as #rt::SqlType>::Null)
    }

    /// `U`, or `Option<U>` if `ty` is an `Option`.
    fn map(&self, ty: TokenStream, to: TokenStream) -> TokenStream {
        let rt = &self.rt;
        quote!(<#ty as #rt::SqlType>::Map<#to>)
    }

    /// The path of the module with a table's types.
    fn module(&self, source: &Source) -> Option<TokenStream> {
        match source {
            Source::Table(path) => Some(quote!(#path)),
            Source::Nullable(inner) => self.module(inner),
            Source::Link { from, name } => {
                let from = self.module(from)?;
                let link = format_ident!("{LINK}{}", plain(name));
                Some(quote!(#from::#link))
            }
            _ => None,
        }
    }

    /// The type of a column of a source.
    fn column(&self, source: &Source, name: &Ident) -> Option<TokenStream> {
        match source {
            Source::Table(path) => Some(quote!(#path::#name)),
            Source::Nullable(inner) => {
                let ty = self.column(inner, name)?;
                Some(self.null(ty))
            }
            Source::Link { from, name: link } => {
                let module = self.module(source)?;
                let key = self.column(from, &format_ident!("{LINK_KEY}{}", plain(link)))?;
                let rt = &self.rt;
                Some(quote!(<#key as #rt::SqlType>::Carry<#module::#name>))
            }
            _ => None,
        }
    }

    /// The type of the result of a closure on these rows.
    fn closure_type(&self, call: &ExprMethodCall, rows: &[Source]) -> Option<TokenStream> {
        let Some(Expr::Closure(closure)) = call.args.first() else {
            return None;
        };
        self.type_with(&closure.body, &bindings(&closure.inputs), rows)
    }

    fn type_with(&self, expr: &Expr, names: &[Ident], rows: &[Source]) -> Option<TokenStream> {
        let mut inner = Queries::empty(self.rt.clone());
        for (name, source) in names.iter().zip(rows) {
            inner.variables.insert(name.to_string(), vec![source.clone()]);
        }
        inner.type_of(expr)
    }

    /// The Rust type of an expression, where the code shows it. `None` asks the user to
    /// write it.
    fn type_of(&self, expr: &Expr) -> Option<TokenStream> {
        match expr {
            Expr::Paren(inner) => self.type_of(&inner.expr),
            Expr::Field(field) => self.field_type(field),
            Expr::Binary(binary) => match binary.op {
                BinOp::Add(_) | BinOp::Sub(_) | BinOp::Mul(_) => self.type_of(&binary.left),
                BinOp::Eq(_)
                | BinOp::Ne(_)
                | BinOp::Lt(_)
                | BinOp::Le(_)
                | BinOp::Gt(_)
                | BinOp::Ge(_)
                | BinOp::And(_)
                | BinOp::Or(_) => Some(quote!(bool)),
                _ => None,
            },
            Expr::Unary(unary) => match unary.op {
                UnOp::Not(_) => Some(quote!(bool)),
                UnOp::Neg(_) => self.type_of(&unary.expr),
                _ => None,
            },
            Expr::MethodCall(call) => self.call_type(call),
            Expr::Call(call) => match (&*call.func, call.args.first()) {
                (Expr::Path(f), Some(Expr::Lit(literal))) if f.path.is_ident("value") => {
                    match &literal.lit {
                        Lit::Str(_) => Some(quote!(::std::string::String)),
                        Lit::Bool(_) => Some(quote!(bool)),
                        _ => None,
                    }
                }
                _ => None,
            },
            _ => None,
        }
    }

    fn field_type(&self, field: &ExprField) -> Option<TokenStream> {
        // `g.key.0`
        if let (Member::Unnamed(index), Expr::Field(base)) = (&field.member, &*field.base) {
            let (key, names, rows) = self.group_key(base)?;
            let Expr::Tuple(tuple) = key else { return None };
            return self.type_with(tuple.elems.iter().nth(index.index as usize)?, &names, &rows);
        }
        if let Some((key, names, rows)) = self.group_key(field) {
            return self.type_with(&key, &names, &rows);
        }
        let Member::Named(name) = &field.member else {
            return None;
        };
        match &self.sources(&field.base)[..] {
            [source] => self.column(source, name),
            _ => None,
        }
    }

    fn group_key(&self, field: &ExprField) -> Option<(Expr, Vec<Ident>, Vec<Source>)> {
        let Member::Named(name) = &field.member else {
            return None;
        };
        match &self.sources(&field.base)[..] {
            [Source::Group { key, names, rows }] if name == "key" => {
                Some(((**key).clone(), names.clone(), rows.clone()))
            }
            _ => None,
        }
    }

    fn call_type(&self, call: &ExprMethodCall) -> Option<TokenStream> {
        let rt = &self.rt;
        let method = call.method.to_string();
        match method.as_str() {
            "count" | "count_where" | "count_distinct" => return Some(quote!(i64)),
            "any" | "exist" | "is_in" | "is_null" | "is_not_null" | "is_distinct_from"
            | "between" | "contains" | "starts_with" | "ends_with" | "eq" | "ne" | "lt" | "le"
            | "gt" | "ge" | "and" | "or" => return Some(quote!(bool)),
            "divide" => return Some(quote!(::core::option::Option<f64>)),
            "min" | "max" | "sum" | "avg" | "first" => {
                let rows = self.sources(&call.receiver);
                let (rows, may_be_empty) = match &rows[..] {
                    [Source::Group { rows, .. }] => (rows.clone(), false),
                    [Source::Totals(rows)] => (rows.clone(), true),
                    // Only a link to many rows has these methods, and it is named like the
                    // function of their table.
                    [Source::Link { name, .. }] => (vec![Source::table(name.clone().into())], true),
                    [_] => (rows, true),
                    _ => return None,
                };
                let ty = self.closure_type(call, &rows)?;
                let ty = match method.as_str() {
                    "sum" => quote!(#rt::SumOf<#ty>),
                    "avg" => self.map(ty, quote!(f64)),
                    _ => ty,
                };
                return Some(if may_be_empty { self.null(ty) } else { ty });
            }
            _ => {}
        }
        let ty = self.type_of(&call.receiver)?;
        Some(match method.as_str() {
            "to_lowercase" | "to_uppercase" | "trim" | "trim_start" | "trim_end" | "replace"
            | "substring" | "concat" | "abs" | "round" | "floor" | "ceil" | "start_of_day"
            | "start_of_month" | "start_of_year" | "add_seconds" | "add_days" | "add_months"
            | "clone" => ty,
            "char_count" | "to_integer" | "year" | "month" | "day" | "hour" | "minute"
            | "second" | "seconds_since" => self.map(ty, quote!(i64)),
            "to_text" => self.map(ty, quote!(::std::string::String)),
            "to_float" => self.map(ty, quote!(f64)),
            "coalesce" => match call.args.first().and_then(|other| self.type_of(other)) {
                Some(other) => other,
                None => quote!(<#ty as #rt::SqlType>::Base),
            },
            "nullable" | "remainder" => self.null(ty),
            _ => return None,
        })
    }
}
