# Installable extensions in the alarm application

Optional integrations run as separately downloaded WebAssembly modules inside the alarm application's existing window. The host owns bounded execution, native controls, encrypted state, read-only League access, and constrained HTTP; the LDS module owns all LDS-specific behavior. This satisfies the user's browser-add-on installation model while preserving the alarm app as the default installation, at the cost of a versioned extension interface and runtime in the core executable.
