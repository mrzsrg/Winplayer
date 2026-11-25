// Встраивает в exe ресурсы Windows, в первую очередь иконку из `winplayer.rc`.
//
// Без этого у `winplayer.exe` была иконка приложения по умолчанию: Windows
// берёт её из ресурсов бинарника, а не из файла рядом. Крейт `embed-resource`
// сам находит `rc.exe` из Windows SDK/MSVC, так что дополнительных настроек
// сборке не нужно.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    println!("cargo:rerun-if-changed=winplayer.rc");
    println!("cargo:rerun-if-changed=../../Winplayer.ico");
    embed_resource::compile("winplayer.rc", embed_resource::NONE)
        .manifest_optional()
        .expect("не удалось встроить ресурсы Windows (иконку) в exe");
}
