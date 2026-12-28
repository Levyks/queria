use proc_macro2::TokenStream;
use quote::{ToTokens, format_ident, quote, quote_spanned};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};
use syn::{Error, Field, Fields, Ident, ItemStruct, LitStr, Path, Result, Token, Type};

use crate::adapter::runtime;
use crate::derive::separate;

/// An identifier without `r#`.
pub fn plain(ident: &Ident) -> String {
    ident.to_string().trim_start_matches("r#").to_owned()
}

/// Names inside the module of column types, for types reached through a link.
pub const LINK: &str = "link_";
pub const LINK_KEY: &str = "link_key_";

struct Args {
    name: LitStr,
    cols: Option<Ident>,
}

impl Parse for Args {
    fn parse(input: ParseStream) -> Result<Self> {
        let name = input.parse()?;
        let mut cols = None;
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let option: Ident = input.parse()?;
            if option != "cols" {
                return Err(Error::new(option.span(), "expected `cols = Name`"));
            }
            input.parse::<Token![=]>()?;
            cols = Some(input.parse()?);
        }
        Ok(Args { name, cols })
    }
}

/// `#[belongs_to(Meter, one = owner, many = owned_changes, key = serial)]`
struct BelongsTo {
    row: Path,
    one: Option<Ident>,
    many: Option<Ident>,
    key: Option<Ident>,
}

impl Parse for BelongsTo {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut link = BelongsTo { row: input.parse()?, one: None, many: None, key: None };
        while !input.is_empty() {
            input.parse::<Token![,]>()?;
            if input.is_empty() {
                break;
            }
            let option: Ident = input.parse()?;
            input.parse::<Token![=]>()?;
            let value = Some(input.parse()?);
            match option.to_string().as_str() {
                "one" => link.one = value,
                "many" => link.many = value,
                "key" => link.key = value,
                _ => return Err(Error::new(option.span(), "expected `one`, `many` or `key`")),
            }
        }
        Ok(link)
    }
}

struct Column {
    ident: Ident,
    ty: Type,
    vis: syn::Visibility,
    docs: Vec<syn::Attribute>,
    name: String,
    key: bool,
    generated: bool,
    default: bool,
    link: Option<BelongsTo>,
}

/// Takes our attributes off a field.
fn column(field: &mut Field) -> Result<Column> {
    let ident = field.ident.clone().expect("the fields are named");
    let mut column = Column {
        name: plain(&ident),
        ident,
        ty: field.ty.clone(),
        vis: field.vis.clone(),
        docs: Vec::new(),
        key: false,
        generated: false,
        default: false,
        link: None,
    };
    let mut kept = Vec::new();
    for attribute in std::mem::take(&mut field.attrs) {
        let path = attribute.path();
        if path.is_ident("key") {
            attribute.meta.require_path_only()?;
            column.key = true;
        } else if path.is_ident("generated") {
            attribute.meta.require_path_only()?;
            column.generated = true;
        } else if path.is_ident("default") {
            attribute.meta.require_path_only()?;
            column.default = true;
        } else if path.is_ident("column") {
            column.name = attribute.parse_args::<LitStr>()?.value();
        } else if path.is_ident("belongs_to") {
            column.link = Some(attribute.parse_args()?);
        } else {
            if path.is_ident("doc") || path.is_ident("cfg") {
                column.docs.push(attribute.clone());
            }
            kept.push(attribute);
        }
    }
    field.attrs = kept;
    Ok(column)
}

/// `devicesync_changes` to `DevicesyncChanges`.
fn pascal(name: &str) -> String {
    let words = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    words
        .map(|word| {
            let mut chars = word.chars();
            let first = chars.next().into_iter().flat_map(char::to_uppercase);
            first.chain(chars.flat_map(char::to_lowercase)).collect::<String>()
        })
        .collect()
}

/// `Meter` to `MeterCols`, a second name of the stand-in that other tables can work out.
fn sibling(path: &Path, suffix: &str) -> Path {
    let mut path = path.clone();
    if let Some(last) = path.segments.last_mut() {
        last.ident = Ident::new(&format!("{}{suffix}", last.ident), last.ident.span());
    }
    path
}

pub fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let args: Args = syn::parse2(args)?;
    let mut item: ItemStruct = syn::parse2(input)?;
    let rt = runtime()?;
    let row = item.ident.clone();
    let vis = item.vis.clone();
    let Fields::Named(fields) = &mut item.fields else {
        return Err(Error::new(row.span(), "a table needs named fields"));
    };
    if !item.generics.params.is_empty() {
        return Err(Error::new(item.generics.span(), "a table can't be generic"));
    }
    let columns = fields.named.iter_mut().map(column).collect::<Result<Vec<_>>>()?;
    if columns.is_empty() {
        return Err(Error::new(row.span(), "a table needs a column"));
    }

    let table_name = args.name.value();
    let cols = match args.cols {
        Some(cols) => cols,
        None => {
            let name = pascal(&table_name);
            syn::parse_str::<Ident>(&name).map(|_| Ident::new(&name, args.name.span())).map_err(
                |_| {
                    let message = "this can't be a Rust name; choose one with `cols = Name`";
                    Error::new(args.name.span(), message)
                },
            )?
        }
    };
    if cols == row {
        let message = format!(
            "`{row}` is the name of a row, so its columns need another one: \
             `#[table(\"{table_name}\", cols = {row}s)]`"
        );
        return Err(Error::new(args.name.span(), message));
    }
    let null = format_ident!("{cols}Opt");
    let function = Ident::new(&separate(&cols.to_string(), '_'), cols.span());
    let (alias, null_alias) = (format_ident!("{row}Cols"), format_ident!("{row}ColsOpt"));
    let types_alias = format_ident!("{row}Types");

    let idents: Vec<_> = columns.iter().map(|c| &c.ident).collect();
    let types: Vec<_> = columns.iter().map(|c| &c.ty).collect();
    let inner_types = columns.iter().map(|c| type_from_inside(&c.ty));
    let visible: Vec<_> = columns.iter().map(|c| &c.vis).collect();
    let docs: Vec<_> = columns
        .iter()
        .map(|c| c.docs.iter().map(ToTokens::to_token_stream).collect::<TokenStream>())
        .collect();
    let names: Vec<_> = columns.iter().map(|c| &c.name).collect();
    let labels: Vec<_> = names.iter().map(|n| format!("{table_name}.{n}")).collect();
    let first = idents[0];

    let info = columns.iter().map(|c| {
        let Column { name, ty, key, generated, default, .. } = c;
        let field = plain(&c.ident);
        let kind = quote_spanned!(ty.span()=> <#ty as #rt::SqlType>);
        quote! {
            #rt::ColumnInfo {
                name: #name,
                field: #field,
                kind: #kind::KIND,
                nullable: #kind::NULLABLE,
                key: #key,
                generated: #generated,
                default: #default,
            }
        }
    });
    let keys: Vec<_> = columns.iter().filter(|c| c.key).map(|c| &c.ty).collect();
    let key = match &keys[..] {
        [one] => quote!(<#one as #rt::SqlType>::Base),
        many => quote!((#(#many,)*)),
    };
    // As `TableInfo::generated` chooses it.
    let find = |f: fn(&&Column) -> bool| columns.iter().find(f);
    let made = find(|c| c.key && c.generated)
        .or_else(|| find(|c| c.key && c.default))
        .or_else(|| find(|c| c.generated));
    let generated = match made {
        Some(Column { ty, .. }) => quote!(#ty),
        None => quote!(()),
    };
    let written = columns.iter().filter(|c| !c.generated).map(|c| &c.ident);

    // A row that a `left_join` didn't find has only NULLs, so one in a column that can't
    // be NULL tells them apart.
    let count = columns.len();
    let found = columns.iter().position(|c| c.key).map(|i| quote!(#i..=#i));
    let found = found.unwrap_or_else(|| quote!(0..=#count - 1));

    let mut links = TokenStream::new();
    let mut link_types = TokenStream::new();
    for column in &columns {
        if let Some(link) = &column.link {
            let (methods, types) = expand_link(&rt, &cols, &null, &function, &vis, column, link);
            links.extend(methods);
            link_types.extend(types);
        }
    }

    Ok(quote! {
        #item

        #[doc = concat!("The columns of `", #table_name, "`, for use in queries.")]
        #[derive(Clone, Copy, Debug)]
        #[allow(dead_code)]
        #vis struct #cols {
            #(#docs #visible #idents: #rt::Col<#types, #rt::Backend>,)*
        }

        #[doc = concat!("The columns of `", #table_name, "` after a `left_join`.")]
        #[derive(Clone, Copy, Debug)]
        #[allow(dead_code)]
        #vis struct #null {
            #(#docs #visible #idents: #rt::Col<<#types as #rt::SqlType>::Null, #rt::Backend>,)*
        }

        #[doc(hidden)]
        #[allow(dead_code)]
        #vis type #alias = #cols;
        #[doc(hidden)]
        #[allow(dead_code)]
        #vis type #null_alias = #null;

        #[doc = concat!("A query on `", #table_name, "`.")]
        #[allow(dead_code)]
        #vis fn #function() -> #rt::Query<#cols> {
            #rt::Query::from_table()
        }

        #[doc(hidden)]
        #[allow(non_camel_case_types, non_snake_case, dead_code, unused_imports)]
        #vis mod #function {
            use super::*;
            #(pub type #idents = #inner_types;)*
            #link_types
        }

        #[doc(hidden)]
        #[allow(non_snake_case, unused_imports)]
        #vis use #function as #types_alias;

        const _: () = {
            impl #rt::Cols for #cols {
                type Backend = #rt::Backend;
            }
            impl #rt::Cols for #null {
                type Backend = #rt::Backend;
            }
            impl #rt::Row for #row {
                type Table = #cols;
            }
            impl #rt::Table for #cols {
                type Row = #row;
                type Null = #null;
                type Key = #key;
                type Generated = #generated;
                const INFO: &'static #rt::TableInfo = &#rt::TableInfo {
                    name: #table_name,
                    columns: &[#(#info),*],
                };
                fn at(source: #rt::Source) -> Self {
                    #cols { #(#idents: #rt::Col::new(source, #names)),* }
                }
                fn null_at(source: #rt::Source) -> #null {
                    #null { #(#idents: #rt::Col::new(source, #names)),* }
                }
                fn values(row: &#row) -> ::std::vec::Vec<#rt::Cell> {
                    ::std::vec![#(#rt::Cell::of(&row.#written)),*]
                }
            }
            #[allow(dead_code)]
            impl #row {
                /// What this crate knows about the table.
                pub const TABLE: &'static #rt::TableInfo = <#cols as #rt::Table>::INFO;
            }
            #[allow(dead_code)]
            impl #cols {
                #[doc(hidden)]
                pub fn __source(&self) -> #rt::Source {
                    #rt::source(&self.#first)
                }
            }
            #[allow(dead_code)]
            impl #null {
                #[doc(hidden)]
                pub fn __source(&self) -> #rt::Source {
                    #rt::source(&self.#first)
                }
            }
            impl #rt::Select<#rt::Backend> for #cols {
                type Out = #row;
                type Decoder = #rt::With<#row>;
                fn columns(self, columns: &mut ::std::vec::Vec<#rt::Tree>) -> Self::Decoder {
                    columns.extend([#(#rt::Operand::to_tree(&self.#idents)),*]);
                    #rt::With(|cells| ::core::result::Result::Ok(#row {
                        #(#idents: cells.read(#labels)?),*
                    }))
                }
            }
            impl #rt::Select<#rt::Backend> for #null {
                type Out = ::core::option::Option<#row>;
                type Decoder = #rt::With<Self::Out>;
                fn columns(self, columns: &mut ::std::vec::Vec<#rt::Tree>) -> Self::Decoder {
                    columns.extend([#(#rt::Operand::to_tree(&self.#idents)),*]);
                    #rt::With(|cells| {
                        let mut values: [#rt::Value; #count] =
                            ::core::array::from_fn(|_| cells.raw());
                        if values[#found].iter().all(|v| ::core::matches!(v, #rt::Value::Null)) {
                            return ::core::result::Result::Ok(::core::option::Option::None);
                        }
                        let mut values = values.iter_mut().map(::core::mem::take);
                        let mut cells = #rt::Cells::new(&mut values);
                        ::core::result::Result::Ok(::core::option::Option::Some(#row {
                            #(#idents: cells.read(#labels)?),*
                        }))
                    })
                }
            }
        };

        #links
    })
}

/// `change.meter()` and `meter.changes()`.
fn expand_link(
    rt: &TokenStream,
    cols: &Ident,
    null: &Ident,
    function: &Ident,
    vis: &syn::Visibility,
    column: &Column,
    link: &BelongsTo,
) -> (TokenStream, TokenStream) {
    let (field, ty, name) = (&column.ident, &column.ty, &column.name);
    let text = plain(field);
    let one = link.one.clone().unwrap_or_else(|| {
        let name = text.strip_suffix("_id").unwrap_or(&text);
        syn::parse_str(name).unwrap_or_else(|_| Ident::new_raw(name, field.span()))
    });
    let many = link.many.clone().unwrap_or_else(|| Ident::new(&function.to_string(), field.span()));
    let row = &link.row;
    let (target, target_null) = (sibling(row, "Cols"), sibling(row, "ColsOpt"));
    let info = quote!(<#target as #rt::Table>::INFO);
    // Comparing the columns makes the compiler check that their types agree.
    let (to, check) = match &link.key {
        Some(key) => {
            let check = quote_spanned!(ty.span()=> let _ = from.#field.eq(to.#key););
            (quote!(#rt::field_name(#info, stringify!(#key))), check)
        }
        None => {
            let check = quote_spanned! {ty.span()=>
                let _: ::core::option::Option<<#target as #rt::Table>::Key> =
                    ::core::option::Option::<<#ty as #rt::SqlType>::Base>::None;
                let _ = (from, to);
            };
            (quote!(#rt::single_key(#info)), check)
        }
    };
    let follow = quote! {
        const LINK: #rt::Link = #rt::Link { table: #info, from: #name, to: #to };
        let source = self.__source().follow(LINK);
    };
    let one_doc = format!("The `{}` this row belongs to.", row.to_token_stream());
    let many_doc = format!("The `{function}` that belong to this row.");
    // Through a nullable key there may be no other row.
    let nullable = is_option(ty);
    let (returns, at) =
        if nullable { (&target_null, quote!(null_at)) } else { (&target, quote!(at)) };
    let mut methods = quote! {
        #[allow(dead_code)]
        impl #cols {
            #[doc = #one_doc]
            pub fn #one(self) -> #returns {
                #follow
                <#target as #rt::Table>::#at(source)
            }
        }
        #[allow(dead_code)]
        impl #null {
            #[doc = #one_doc]
            pub fn #one(self) -> #target_null {
                #follow
                <#target as #rt::Table>::null_at(source)
            }
        }
        #[allow(dead_code)]
        impl #target {
            #[doc = #many_doc]
            pub fn #many(self) -> #rt::Many<#cols> {
                #rt::Many::new(#name, self.__source(), const { #to })
            }
        }
        #[allow(dead_code)]
        impl #target_null {
            #[doc = #many_doc]
            pub fn #many(self) -> #rt::Many<#cols> {
                #rt::Many::new(#name, self.__source(), const { #to })
            }
        }
        #[allow(dead_code)]
        const _: fn(#cols, #target) = |from, to| { #check };
    };
    // So that `row!` can name the types of `change.meter().model` and, when the link was
    // renamed, of `meter.owned_changes()`.
    // Private here is visible to the parent of the module the types are in.
    let inner = match vis {
        syn::Visibility::Inherited => quote!(pub(super)),
        _ => quote!(pub(crate)),
    };
    let one_name = plain(&one);
    let (module, key) = (format_ident!("{LINK}{one_name}"), format_ident!("{LINK_KEY}{one_name}"));
    let target_module = from_inside(sibling(row, "Types"));
    let ty = type_from_inside(ty);
    let types = quote! {
        #inner use #target_module as #module;
        pub type #key = #ty;
    };
    if link.many.is_some() {
        methods.extend(quote! {
            #[doc(hidden)]
            #[allow(unused_imports)]
            #vis use #function as #many;
        });
    }
    (methods, types)
}

/// A path as written next to the table, for use one module deeper.
fn from_inside(mut path: Path) -> Path {
    let first = path.segments[0].ident.clone();
    let up = Ident::new("super", first.span());
    if first == "self" {
        path.segments[0].ident = up;
    } else if first != "crate" && path.leading_colon.is_none() {
        path.segments.insert(0, up.into());
    }
    path
}

/// The same for a type. Only paths that say where they start need it, as the module imports
/// everything around it.
fn type_from_inside(ty: &Type) -> Type {
    struct Deeper;
    impl VisitMut for Deeper {
        fn visit_path_mut(&mut self, path: &mut Path) {
            visit_mut::visit_path_mut(self, path);
            if path.segments.first().is_some_and(|s| s.ident == "self" || s.ident == "super") {
                *path = from_inside(path.clone());
            }
        }
    }
    let mut ty = ty.clone();
    Deeper.visit_type_mut(&mut ty);
    ty
}

fn is_option(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => path.path.segments.last().is_some_and(|s| s.ident == "Option"),
        Type::Group(group) => is_option(&group.elem),
        Type::Paren(paren) => is_option(&paren.elem),
        _ => false,
    }
}
