use proc_macro2::TokenStream;
use quote::quote;
use syn::{Error, ItemFn, Result};

pub fn expand(args: TokenStream, input: TokenStream) -> Result<TokenStream> {
    let rt = crate::adapter::runtime()?;
    let function: ItemFn = syn::parse2(input)?;
    let (attrs, name, inputs) = (&function.attrs, &function.sig.ident, &function.sig.inputs);
    let (output, block) = (&function.sig.output, &function.block);
    if inputs.len() != 1 {
        let message = "a database test has one parameter: `db: Db`";
        return Err(Error::new_spanned(&function.sig, message));
    }
    let migrations = if args.is_empty() { quote!(&[]) } else { quote!(#args) };
    let run = match function.sig.asyncness {
        Some(_) => quote! {
            async fn run(#inputs) #output #block
            #rt::async_test(#migrations, run)
        },
        None => quote! {
            fn run(#inputs) #output #block
            run(#rt::test_database(#migrations))
        },
    };
    Ok(quote! {
        #(#attrs)*
        #[::core::prelude::v1::test]
        fn #name() #output {
            #run
        }
    })
}
