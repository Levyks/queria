# oracle-rs-queria

The driver for Oracle that [`queria-oracle`](https://crates.io/crates/queria-oracle) uses. It is written in Rust, runs on tokio, and needs no Oracle client.

It is made from [`oracle-rs`](https://github.com/stiang/oracle-rs) by Stian Grytøyr, and its library is still called `oracle_rs`. Queria needed some things that were easier to build into the protocol from the start than to add: keeping a connection after an error or a cancelled call, large values and results, and exact numbers. The part that speaks to the server was written anew for that, and what Queria has no use for was left out.

**In an app, use `queria-oracle`**, which gives you this driver as `queria_oracle::oracle_rs`. This crate follows what Queria needs, so its functions can change with any version. If you want a driver by itself, look at `oracle-rs`.

It is tested with Oracle 21 and 23.

Licensed under MIT or Apache 2.0, as `oracle-rs` is. `NOTICE` says what comes from python-oracledb and OracleNIO.
