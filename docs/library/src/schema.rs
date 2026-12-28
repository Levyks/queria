// Written by `queria generate` from the database's schema. Changes here are lost.

use queria_sqlite::prelude::*;

#[table("authors")]
#[derive(Clone, Debug, PartialEq)]
pub struct Author {
    #[key]
    #[default]
    pub id: i64,
    pub name: String,
    pub country: Option<String>,
}

#[table("books")]
#[derive(Clone, Debug, PartialEq)]
pub struct Book {
    #[key]
    #[default]
    pub id: i64,
    pub title: String,
    #[belongs_to(Author)]
    pub author_id: i64,
    pub year: Option<i64>,
    #[default]
    pub copies: i64,
}

#[table("loans")]
#[derive(Clone, Debug, PartialEq)]
pub struct Loan {
    #[key]
    #[default]
    pub id: i64,
    #[belongs_to(Book)]
    pub book_id: i64,
    pub reader: String,
    #[default]
    pub state: super::LoanState,
    pub due: jiff::civil::Date,
    #[default]
    pub renewals: i64,
}

/// Every table above, for `check_schema`.
pub const TABLES: &[&queria_sqlite::TableInfo] = &[Author::TABLE, Book::TABLE, Loan::TABLE];

/// The files in the migrations folder, for `migrate`.
pub const MIGRATIONS: &[queria_sqlite::Migration<'static>] =
    queria_sqlite::migrations!["../migrations/V1__library.sql",];
