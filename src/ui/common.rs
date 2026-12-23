use adw::prelude::*;
use gtk::glib;

pub fn copy_text_to_clipboard(text: &str) -> bool {
    let Some(display) = gtk::gdk::Display::default() else {
        return false;
    };

    display.clipboard().set_text(text);
    true
}

pub fn open_path_in_file_manager(path: &str) -> Result<(), glib::Error> {
    let file = gtk::gio::File::for_path(path);
    gtk::gio::AppInfo::launch_default_for_uri(
        file.uri().as_str(),
        None::<&gtk::gio::AppLaunchContext>,
    )
}

pub fn clear_box(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub fn clear_list_box(list: &gtk::ListBox) {
    let mut child = list.first_child();
    while let Some(row) = child {
        child = row.next_sibling();
        list.remove(&row);
    }
}
