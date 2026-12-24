use proc_macro2::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Error, Fields, LitStr, Result, spanned::Spanned};

use crate::adapter::runtime;

/// The associated types every type without `Option` has.
fn associated(rt: &TokenStream) -> TokenStream {
    quote! {
        type Base = Self;
        type Null = ::core::option::Option<Self>;
        type Map<__U: #rt::SqlType<Base = __U>> = __U;
        type Carry<__U: #rt::SqlType> = __U;
    }
}

pub fn sql_enum(input: TokenStream) -> Result<TokenStream> {
    let input: DeriveInput = syn::parse2(input)?;
    let rt = runtime()?;
    let Data::Enum(data) = &input.data else {
        return Err(Error::new(input.ident.span(), "`SqlEnum` is for enums"));
    };
    let (mut rename, mut stored) = (None, None);
    for attribute in input.attrs.iter().filter(|a| a.path().is_ident("sql")) {
        attribute.parse_nested_meta(|meta| {
            if meta.path.is_ident("type") {
                stored = Some(meta.value()?.parse::<LitStr>()?);
            } else if meta.path.is_ident("rename_all") {
                rename = Some(Style::parse(&meta.value()?.parse()?)?);
            } else {
                return Err(meta.error("expected `rename_all` or `type`"));
            }
            Ok(())
        })?;
    }
    let kind = match stored {
        Some(name) => quote!(#rt::Kind::Named(#name)),
        None => quote!(#rt::Kind::Text),
    };
    let (mut variants, mut texts) = (Vec::new(), Vec::<String>::new());
    for variant in &data.variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(Error::new(variant.span(), "a variant stored as text can't have fields"));
        }
        let mut text = None;
        for attribute in variant.attrs.iter().filter(|a| a.path().is_ident("sql")) {
            text = Some(attribute.parse_args::<LitStr>()?.value());
        }
        let name = variant.ident.to_string();
        let text = text.unwrap_or_else(|| rename.map_or(name.clone(), |style| style.apply(&name)));
        if texts.contains(&text) {
            let message = format!("another variant is also stored as `{text}`");
            return Err(Error::new(variant.span(), message));
        }
        variants.push(&variant.ident);
        texts.push(text);
    }
    let (name, associated) = (&input.ident, associated(&rt));
    let expected = format!("one of {}", texts.join(", "));
    Ok(quote! {
        impl #rt::Element for #name {}
        impl #rt::SqlType for #name {
            #associated
            const KIND: #rt::Kind = #kind;
            fn to_value(&self) -> #rt::Value {
                #rt::Value::Text(::std::string::String::from(match self {
                    #(Self::#variants => #texts,)*
                }))
            }
            fn from_value(value: #rt::Value) -> ::core::result::Result<Self, #rt::Mismatch> {
                match &value {
                    #rt::Value::Text(text) => match text.as_str() {
                        #(#texts => ::core::result::Result::Ok(Self::#variants),)*
                        _ => ::core::result::Result::Err(#rt::Mismatch::new(#expected, &value)),
                    },
                    _ => ::core::result::Result::Err(#rt::Mismatch::new(#expected, &value)),
                }
            }
        }
    })
}

#[derive(Clone, Copy)]
enum Style {
    Separated { by: char, upper: bool },
    Joined { upper: bool },
    Camel,
}

impl Style {
    fn parse(text: &LitStr) -> Result<Self> {
        Ok(match text.value().as_str() {
            "snake_case" => Style::Separated { by: '_', upper: false },
            "SCREAMING_SNAKE_CASE" => Style::Separated { by: '_', upper: true },
            "kebab-case" => Style::Separated { by: '-', upper: false },
            "lowercase" => Style::Joined { upper: false },
            "UPPERCASE" => Style::Joined { upper: true },
            "camelCase" => Style::Camel,
            _ => {
                let message = "expected \"snake_case\", \"SCREAMING_SNAKE_CASE\", \"kebab-case\", \
                               \"lowercase\", \"UPPERCASE\" or \"camelCase\"";
                return Err(Error::new(text.span(), message));
            }
        })
    }

    fn apply(self, name: &str) -> String {
        match self {
            Style::Separated { by, upper: true } => separate(name, by).to_uppercase(),
            Style::Separated { by, .. } => separate(name, by),
            Style::Joined { upper: true } => name.to_uppercase(),
            Style::Joined { .. } => name.to_lowercase(),
            Style::Camel => {
                let mut chars = name.chars();
                let first = chars.next().into_iter().flat_map(char::to_lowercase);
                first.chain(chars).collect()
            }
        }
    }
}

/// `MeterChanges` to `meter_changes`.
pub fn separate(name: &str, by: char) -> String {
    let mut out = String::new();
    for (i, c) in name.char_indices() {
        if c.is_uppercase() && i > 0 && !out.ends_with(by) {
            out.push(by);
        }
        out.extend(c.to_lowercase());
    }
    out
}

pub fn sql_type(input: TokenStream) -> Result<TokenStream> {
    let input: DeriveInput = syn::parse2(input)?;
    let rt = runtime()?;
    let inner = match &input.data {
        Data::Struct(data) if data.fields.len() == 1 => {
            data.fields.iter().next().expect("there is one field")
        }
        _ => {
            let message = "`SqlType` is for structs with one field; use `SqlEnum` for enums";
            return Err(Error::new(input.ident.span(), message));
        }
    };
    let (name, ty, associated) = (&input.ident, &inner.ty, associated(&rt));
    let mut stored = None;
    for attribute in input.attrs.iter().filter(|a| a.path().is_ident("sql")) {
        attribute.parse_nested_meta(|meta| {
            if !meta.path.is_ident("type") {
                return Err(meta.error("expected `type`"));
            }
            stored = Some(meta.value()?.parse::<LitStr>()?);
            Ok(())
        })?;
    }
    let kind = match stored {
        Some(name) => quote!(#rt::Kind::Named(#name)),
        None => quote!(<#ty as #rt::SqlType>::KIND),
    };
    let member = match &inner.ident {
        Some(field) => quote!(#field),
        None => quote!(0),
    };
    Ok(quote! {
        impl #rt::Element for #name {}
        impl #rt::SqlType for #name {
            #associated
            const KIND: #rt::Kind = #kind;
            fn to_value(&self) -> #rt::Value {
                #rt::SqlType::to_value(&self.#member)
            }
            fn from_value(value: #rt::Value) -> ::core::result::Result<Self, #rt::Mismatch> {
                <#ty as #rt::SqlType>::from_value(value).map(|value| Self { #member: value })
            }
        }
    })
}

pub fn from_row(input: TokenStream) -> Result<TokenStream> {
    let input: DeriveInput = syn::parse2(input)?;
    let rt = runtime()?;
    let fields = match &input.data {
        Data::Struct(data) if matches!(data.fields, Fields::Named(_)) => &data.fields,
        _ => {
            let message = "`FromRow` is for structs with named fields";
            return Err(Error::new(input.ident.span(), message));
        }
    };
    let mut reads = Vec::new();
    for field in fields {
        let ident = field.ident.as_ref().expect("the fields are named");
        let mut column = crate::table::plain(ident);
        for attribute in field.attrs.iter().filter(|a| a.path().is_ident("column")) {
            column = attribute.parse_args::<LitStr>()?.value();
        }
        reads.push(quote!(#ident: row.take(#column)?));
    }
    let name = &input.ident;
    Ok(quote! {
        impl #rt::FromRow for #name {
            fn from_row(row: &mut #rt::RawRow) -> #rt::Result<Self> {
                ::core::result::Result::Ok(Self { #(#reads),* })
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles() {
        let apply = |style: &str| {
            Style::parse(&LitStr::new(style, proc_macro2::Span::call_site()))
                .unwrap()
                .apply("InProgress")
        };
        assert_eq!(apply("snake_case"), "in_progress");
        assert_eq!(apply("SCREAMING_SNAKE_CASE"), "IN_PROGRESS");
        assert_eq!(apply("kebab-case"), "in-progress");
        assert_eq!(apply("camelCase"), "inProgress");
        assert_eq!(apply("lowercase"), "inprogress");
    }
}
