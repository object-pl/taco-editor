//! The iroh transport: addressing by public key, hole punching, relay as the fallback, the peer
//! directory kept in `refs/taco/<group>/peers`, and the choice of connection path (spec 10).
//!
//! Patterns: Strategy (path), Decorator (encryption, compression, reconnection, logging),
//! Proxy (the remote node as a `Workspace`). Nothing is implemented yet.
