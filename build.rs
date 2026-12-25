// 탐색기와 작업 표시줄 고정 아이콘은 실행 파일 안의 아이콘을 쓴다. 그림은 main.rs의 icon()과 같다.
fn main() {
    println!("cargo:rerun-if-changed=app.ico");
    winresource::WindowsResource::new()
        .set_icon("app.ico")
        .set("FileDescription", "ThunderCap")
        .set("ProductName", "ThunderCap")
        .compile()
        .expect("아이콘을 넣지 못했습니다");
}
