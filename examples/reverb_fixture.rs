//! Test-only native Reverb process. The finite interop runner supplies an empty
//! isolated application directory and all synthetic configuration; no `.env` used.
fn main() -> std::process::ExitCode {
    laravel::Application::configure().run()
}
