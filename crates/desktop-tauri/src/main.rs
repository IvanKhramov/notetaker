#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    notetaker_desktop::run().expect("Не удалось запустить Notetaker");
}
