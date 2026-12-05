fn main() -> std::process::ExitCode {
    mithaq_cli::export_main(&venue_desk::catalog(), &venue_desk::deployment())
}
