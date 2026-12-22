use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Expr, FieldValue, Ident, Member, Pat, Path, Result, Token, braced, spanned::Spanned};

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

pub fn expand(input: TokenStream, upsert: bool) -> Result<TokenStream> {
    let rt = crate::adapter::runtime()?;
    let Insert { table, fields, keep, list } = syn::parse2(input)?;
    if let (false, Some(first)) = (upsert, keep.first()) {
        return Err(syn::Error::new(first.span(), "`keep` belongs in `upsert!`"));
    }
    let names: Vec<_> = fields.iter().map(|(name, _)| crate::table::plain(name)).collect();
    let sets = fields.iter().map(|(name, value)| {
        // On the value, so a wrong type is reported there.
        let set = Ident::new("set", value.span());
        quote!(__c.#name.#set(#value))
    });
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
