use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{
    Expr, ExprStruct, FieldValue, Ident, Member, Pat, Path, Result, Token, braced, spanned::Spanned,
};

mod keyword {
    syn::custom_keyword!(keep);
}

struct Insert {
    table: Path,
    fields: Vec<(Ident, Expr)>,
    keep: Vec<Ident>,
    list: Option<(Pat, Expr)>,
}

impl Parse for Insert {
    fn parse(input: ParseStream) -> Result<Self> {
        let table = input.call(Path::parse_mod_style)?;
        let body;
        braced!(body in input);
        let mut fields = Vec::new();
        for field in body.parse_terminated(FieldValue::parse, Token![,])? {
            let Member::Named(name) = field.member else {
                return Err(syn::Error::new(field.member.span(), "expected a column name"));
            };
            fields.push((name, field.expr));
        }
        let (mut keep, mut list) = (Vec::new(), None);
        while !input.is_empty() {
            if input.peek(keyword::keep) {
                input.parse::<keyword::keep>()?;
                keep.extend(Punctuated::<Ident, Token![,]>::parse_separated_nonempty(input)?);
            } else {
                input.parse::<Token![for]>()?;
                let pat = input.call(Pat::parse_multi_with_leading_vert)?;
                input.parse::<Token![in]>()?;
                list = Some((pat, input.parse()?));
            }
        }
        Ok(Insert { table, fields, keep, list })
    }
}

/// `column = value`. See `Given` in the crate `queria`.
pub fn assign(
    rt: &TokenStream,
    column: &TokenStream,
    value: &TokenStream,
    at: Span,
) -> TokenStream {
    // On the value, so a wrong type is reported there.
    let set = Ident::new("set", at);
    quote!({
        #[allow(unused_imports)]
        use #rt::{SetBorrowed as _, SetValue as _};
        #rt::Given::new(#column, #value).#set()
    })
}

/// `u { name: &name, admin }` becomes a list like `[u.name.set(&name), u.admin.set(admin)]`.
pub fn assignments(input: TokenStream) -> Result<TokenStream> {
    let rt = crate::adapter::runtime()?;
    let ExprStruct { path, fields, dot2_token, .. } = syn::parse2(input)?;
    if let Some(dots) = dot2_token {
        return Err(syn::Error::new(dots.span(), "name every column that changes"));
    }
    let mut seen = Vec::new();
    let sets = fields.iter().map(|FieldValue { member, expr, .. }| {
        let Member::Named(name) = member else {
            return Err(syn::Error::new(member.span(), "expected a column name"));
        };
        if seen.contains(&name) {
            return Err(syn::Error::new(name.span(), "this column is set twice"));
        }
        seen.push(name);
        Ok(assign(&rt, &quote!(#path.#name), &quote!(#expr), expr.span()))
    });
    let sets = sets.collect::<Result<Vec<_>>>()?;
    Ok(quote!([#(#sets),*]))
}

pub fn expand(input: TokenStream, upsert: bool) -> Result<TokenStream> {
    let rt = crate::adapter::runtime()?;
    let Insert { table, fields, keep, list } = syn::parse2(input)?;
    if let (false, Some(first)) = (upsert, keep.first()) {
        return Err(syn::Error::new(first.span(), "`keep` belongs in `upsert!`"));
    }
    let names: Vec<_> = fields.iter().map(|(name, _)| crate::table::plain(name)).collect();
    let sets = fields
        .iter()
        .map(|(name, value)| assign(&rt, &quote!(__c.#name), &quote!(#value), value.span()));
    let push = quote!(__insert.push(|__c| [#(#sets),*]););
    let push = match &list {
        Some((pat, list)) => quote!(for #pat in #list { #push }),
        None => push,
    };
    let table = quote!(<#table as #rt::Row>::Table);
    let check = quote_spanned! {table.span()=>
        const _: () = #rt::check_insert(<#table as #rt::Table>::INFO, &[#(#names),*]);
    };
    let finish = if upsert {
        quote!(__insert.upsert(|__c| [#(#rt::column_name(__c.#keep)),*]))
    } else {
        quote!(__insert)
    };
    Ok(quote! {{
        #check
        let mut __insert = #rt::Insert::<#table>::new();
        #push
        #finish
    }})
}
