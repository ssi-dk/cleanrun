fn main() {
    let git2 = vergen_git2::Git2Builder::default()
        // Full commit SHA in --version, so deployments can verify the exact source.
        .sha(false)
        .dirty(true)
        .commit_date(true)
        .build()
        .unwrap();
    vergen_git2::Emitter::default()
        .add_instructions(&git2)
        .unwrap()
        .emit()
        .unwrap();
}
