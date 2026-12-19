use snapctl_core::fixture;
fn main() -> anyhow::Result<()> {
    let path = std::env::args_os().nth(1).expect("provide an output .mkv");
    fixture::generate(path.as_ref())?;
    fixture::verify(path.as_ref())
}
