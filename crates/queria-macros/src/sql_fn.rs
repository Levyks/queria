use proc_macro2::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Attribute, Error, Ident, LitStr, Result, Token, Type, Visibility, parenthesized};

struct Function {
    attrs: Vec<Attribute>,
    vis: Visibility,
    name: Ident,
    args: Vec<(Ident, Type)>,
    returns: Type,
    sql: LitStr,
}

impl Parse for Function {
    fn parse(input: ParseStream) -> Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let vis = input.parse()?;
        input.parse::<Token![fn]>()?;
        let name = input.parse()?;
        let list;
        parenthesized!(list in input);
        let args = list.parse_terminated(
            |arg| {
                let name = arg.parse()?;
                arg.parse::<Token![:]>()?;
                Ok((name, arg.parse()?))
            },
            Token![,],
        )?;
        input.parse::<Token![->]>()?;
        let returns = input.parse()?;
        input.parse::<Token![=]>()?;
        let sql = input.parse()?;
        input.parse::<Token![;]>()?;
        Ok(Function { attrs, vis, name, args: args.into_iter().collect(), returns, sql })
    }
}

struct Functions(Vec<Function>);

impl Parse for Functions {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut list = Vec::new();
        while !input.is_empty() {
            list.push(input.parse()?);
        }
        Ok(Functions(list))
    }
}

pub fn expand(input: TokenStream) -> Result<TokenStream> {
    let rt = crate::adapter::runtime()?;
    let mut out = TokenStream::new();
    for Function { attrs, vis, name, args, returns, sql } in syn::parse2::<Functions>(input)?.0 {
        let text = sql.value();
        for (i, (arg, _)) in args.iter().enumerate() {
            if !text.contains(&format!("{{{i}}}")) {
                return Err(Error::new(arg.span(), format!("the SQL doesn't use `{{{i}}}`")));
            }
        }
        if text.contains(&format!("{{{}}}", args.len())) {
            let message =
                format!("the SQL uses `{{{}}}`, but there is no such argument", args.len());
            return Err(Error::new(sql.span(), message));
        }
        let (names, types): (Vec<_>, Vec<_>) = args.into_iter().unzip();
        out.extend(quote! {
            #(#attrs)*
            #vis fn #name(
                #(#names: impl #rt::IntoExpr<#types, #rt::Backend>),*
            ) -> #rt::Expr<#returns, #rt::Backend> {
                #rt::template(#sql, ::std::vec![#(#rt::IntoExpr::into_tree(#names)),*])
            }
        });
    }
    Ok(out)
}
