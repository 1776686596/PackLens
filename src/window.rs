use adw::prelude::*;
use adw::subclass::prelude::*;
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tokio_util::sync::CancellationToken;

use crate::i18n::{pick, Language};
use crate::settings::Settings;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PageId {
    Panorama,
    DevEnv,
    Disk,
    Cleanup,
    Process,
}

impl PageId {
    const ALL: [Self; 5] = [
        Self::Panorama,
        Self::DevEnv,
        Self::Disk,
        Self::Cleanup,
        Self::Process,
    ];

    fn from_index(index: i32) -> Option<Self> {
        match index {
            0 => Some(Self::Panorama),
            1 => Some(Self::DevEnv),
            2 => Some(Self::Disk),
            3 => Some(Self::Cleanup),
            4 => Some(Self::Process),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Panorama => "panorama",
            Self::DevEnv => "devenv",
            Self::Disk => "disk",
            Self::Cleanup => "cleanup",
            Self::Process => "process",
        }
    }

    fn title(self, lang: Language) -> &'static str {
        match self {
            Self::Panorama => pick(lang, "软件全景", "Software Panorama"),
            Self::DevEnv => pick(lang, "开发环境", "Dev Environment"),
            Self::Disk => pick(lang, "磁盘分析", "Disk Analysis"),
            Self::Cleanup => pick(lang, "清理助手", "Cleanup Assistant"),
            Self::Process => pick(lang, "进程管理", "Process Manager"),
        }
    }

    fn build_page(self, token: &CancellationToken, lang: Language) -> adw::NavigationPage {
        match self {
            Self::Panorama => crate::ui::panorama::build(token, lang),
            Self::DevEnv => crate::ui::devenv::build(token, lang),
            Self::Disk => crate::ui::disk::build(token, lang),
            Self::Cleanup => crate::ui::cleanup::build(token, lang),
            Self::Process => crate::ui::process_manager::build(token, lang),
        }
    }
}

mod imp {
    use adw::prelude::*;
    use adw::subclass::prelude::*;
    use gtk::glib;

    pub struct Window {
        pub main_paned: gtk::Paned,
        pub sidebar_list: gtk::ListBox,
        pub content_stack: gtk::Stack,
    }

    impl Default for Window {
        fn default() -> Self {
            Self {
                main_paned: gtk::Paned::new(gtk::Orientation::Horizontal),
                sidebar_list: gtk::ListBox::new(),
                content_stack: gtk::Stack::new(),
            }
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Window {
        const NAME: &'static str = "PackLensWindow";
        type Type = super::Window;
        type ParentType = adw::ApplicationWindow;
    }

    impl ObjectImpl for Window {
        fn constructed(&self) {
            self.parent_constructed();
            let window = self.obj();
            window.set_title(Some("PackLens"));
            window.set_default_size(960, 640);
            window.setup_ui();
        }
    }

    impl WidgetImpl for Window {}
    impl WindowImpl for Window {}
    impl ApplicationWindowImpl for Window {}
    impl AdwApplicationWindowImpl for Window {}
}

glib::wrapper! {
    pub struct Window(ObjectSubclass<imp::Window>)
        @extends adw::ApplicationWindow, gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget,
                    gtk::Native, gtk::Root, gtk::ShortcutManager,
                    gtk::gio::ActionGroup, gtk::gio::ActionMap;
}

impl Window {
    pub fn new(app: &crate::app::Application) -> Self {
        glib::Object::builder().property("application", app).build()
    }

    fn setup_ui(&self) {
        let imp = self.imp();

        // 显式启用窗口装饰，标题栏使用 libadwaita 推荐的 ToolbarView + HeaderBar。
        self.set_decorated(true);
        self.set_resizable(true);

        let (toolbar_view, window_title) = build_header_and_toolbar(&imp.main_paned);
        let (sidebar_box, lang_label, lang_selector, nav_rows) = build_sidebar(&imp.sidebar_list);

        imp.main_paned.set_wide_handle(true);
        imp.main_paned.set_position(150);
        imp.main_paned.set_resize_start_child(false);
        imp.main_paned.set_resize_end_child(true);
        imp.main_paned.set_shrink_start_child(false);
        imp.main_paned.set_shrink_end_child(true);
        imp.main_paned.set_start_child(Some(&sidebar_box));
        imp.main_paned.set_end_child(Some(&imp.content_stack));

        self.set_content(Some(&toolbar_view));

        let settings = Settings::load();
        let initial_lang = settings.preferred_language();
        lang_selector.set_selected(initial_lang.to_index());

        let state = Rc::new(WindowState {
            window: self.clone(),
            lang_label,
            window_title,
            sidebar_list: imp.sidebar_list.clone(),
            nav_rows,
            content_stack: imp.content_stack.clone(),
            lang: Cell::new(initial_lang),
            settings: RefCell::new(settings),
            scan_token: RefCell::new(CancellationToken::new()),
        });

        state.reset_for_language(initial_lang);
        wire_window_signals(self, &state, &lang_selector);

        if let Some(first) = imp.sidebar_list.row_at_index(0) {
            imp.sidebar_list.select_row(Some(&first));
        }
    }
}

struct WindowState {
    window: Window,
    lang_label: gtk::Label,
    window_title: gtk::Label,
    sidebar_list: gtk::ListBox,
    nav_rows: Vec<gtk::Label>,
    content_stack: gtk::Stack,
    lang: Cell<Language>,
    settings: RefCell<Settings>,
    scan_token: RefCell<CancellationToken>,
}

impl WindowState {
    fn reset_for_language(&self, lang: Language) {
        self.lang.set(lang);

        let title = "PackLens";
        self.window.set_title(Some(title));
        self.window_title.set_label(title);
        self.lang_label.set_label(pick(lang, "语言", "Language"));

        for (label, page_id) in self.nav_rows.iter().zip(PageId::ALL) {
            label.set_label(page_id.title(lang));
        }

        // Cancel in-flight scans from previously instantiated pages and clear them
        // so only the active page (and future visited tabs) will be built lazily.
        self.scan_token.borrow().cancel();
        *self.scan_token.borrow_mut() = CancellationToken::new();

        for page_id in PageId::ALL {
            if let Some(child) = self.content_stack.child_by_name(page_id.name()) {
                self.content_stack.remove(&child);
            }
        }

        if let Some(page_id) = self
            .sidebar_list
            .selected_row()
            .and_then(|row| PageId::from_index(row.index()))
        {
            self.show_page(page_id);
        }
    }

    fn show_page(&self, page_id: PageId) {
        let name = page_id.name();
        if self.content_stack.child_by_name(name).is_none() {
            let token = self.scan_token.borrow().clone();
            let page = page_id.build_page(&token, self.lang.get());
            self.content_stack.add_named(&page, Some(name));
        }
        self.content_stack.set_visible_child_name(name);
    }

    fn cancel_all(&self) {
        self.scan_token.borrow().cancel();
    }
}

fn wire_window_signals(window: &Window, state: &Rc<WindowState>, lang_selector: &gtk::DropDown) {
    {
        let state_ref = state.clone();
        state.sidebar_list.connect_row_selected(move |_, row| {
            if let Some(page_id) = row.and_then(|r| PageId::from_index(r.index())) {
                state_ref.show_page(page_id);
            }
        });
    }

    {
        let state = state.clone();
        window.connect_close_request(move |_| {
            state.cancel_all();
            glib::Propagation::Proceed
        });
    }

    {
        let state = state.clone();
        lang_selector.connect_selected_notify(move |dropdown| {
            let lang = Language::from_index(dropdown.selected());
            if state.lang.get() == lang {
                return;
            }
            {
                let mut settings = state.settings.borrow_mut();
                settings.set_language(lang);
                settings.save();
            }
            state.reset_for_language(lang);
        });
    }
}

fn build_header_and_toolbar(main_paned: &gtk::Paned) -> (adw::ToolbarView, gtk::Label) {
    let header_bar = adw::HeaderBar::new();
    header_bar.set_show_start_title_buttons(true);
    header_bar.set_show_end_title_buttons(true);
    header_bar.set_decoration_layout(Some(":minimize,maximize,close"));

    let window_title = gtk::Label::new(None);
    header_bar.set_title_widget(Some(&window_title));

    let toolbar_view = adw::ToolbarView::new();
    toolbar_view.add_top_bar(&header_bar);
    toolbar_view.set_content(Some(main_paned));
    (toolbar_view, window_title)
}

fn build_sidebar(
    sidebar_list: &gtk::ListBox,
) -> (gtk::Box, gtk::Label, gtk::DropDown, Vec<gtk::Label>) {
    sidebar_list.set_selection_mode(gtk::SelectionMode::Single);
    sidebar_list.add_css_class("navigation-sidebar");

    let nav_rows: Vec<gtk::Label> = PageId::ALL
        .iter()
        .map(|_| {
            let label = gtk::Label::new(None);
            label.set_halign(gtk::Align::Start);
            label.set_margin_top(8);
            label.set_margin_bottom(8);
            label.set_margin_start(12);
            label.set_margin_end(12);
            sidebar_list.append(&label);
            label
        })
        .collect();

    let lang_label = gtk::Label::new(None);
    lang_label.set_halign(gtk::Align::Start);

    let lang_selector = gtk::DropDown::from_strings(&["中文", "English"]);
    lang_selector.set_hexpand(true);

    let lang_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    lang_box.set_margin_top(12);
    lang_box.set_margin_bottom(8);
    lang_box.set_margin_start(12);
    lang_box.set_margin_end(12);
    lang_box.append(&lang_label);
    lang_box.append(&lang_selector);

    let sidebar_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
    sidebar_box.set_size_request(150, -1);
    sidebar_box.append(&lang_box);
    sidebar_box.append(sidebar_list);

    (sidebar_box, lang_label, lang_selector, nav_rows)
}
