pub mod errors;
pub mod rest_client;
pub mod schema;
pub mod socket_io;
#[allow(clippy::module_inception)]
pub mod volmex;
pub mod ws_client;

#[cfg(test)]
mod fake_socket_io;
#[cfg(test)]
mod schema_tests;
#[cfg(test)]
mod socket_io_tests;
#[cfg(test)]
mod volmex_tests;
#[cfg(test)]
mod ws_client_tests;
