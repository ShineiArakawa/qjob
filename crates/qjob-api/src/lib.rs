//! REST request and response types shared by the server and the client.

pub mod auth;
pub mod job;
pub mod problem;
pub mod reservation;
pub mod resource;
mod timestamp;

#[cfg(test)]
mod tests;
