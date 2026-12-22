fn main() {
    println!("cargo:rerun-if-env-changed=WOOM_VERSION");
    println!("cargo:rerun-if-env-changed=WOOM_COMMIT_HASH");
    shadow_rs::ShadowBuilder::builder().build().unwrap();
}
