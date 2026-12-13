//! Selection, the layers over the list, keyboard movement and search.

use super::*;
use crate::swipe::{Pointer, Step};
use gpui::{DismissEvent, ScrollEvent, TouchPhase};

impl MailApp {
    /// Mail is in view: neither Chat nor the calendar is.
    pub fn mail_in_view(&self) -> bool {
        self.chat_view.is_none() && !self.calendar_view
    }

    /// Chat or the calendar gives way to mail.
    fn leave_panes(&mut self, cx: &mut Context<Self>) {
        if self.chat_view.take().is_some() {
            self.chat.update(cx, |chat, cx| chat.hide(cx));
        }
        if std::mem::take(&mut self.calendar_view) {
            self.calendar.update(cx, |calendar, cx| calendar.hide(cx));
        }
    }

    pub fn select(&mut self, source: Source, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.close_video_lightbox(window, cx);
        });
        let same = self.source == source && self.query.is_none() && self.mail_in_view();
        self.leave_panes(cx);
        self.close_drawer(cx);
        self.compact_search = false;
        self.context_menu = None;
        self.tag_editor = None;
        self.source = source;
        self.query = None;
        self.beneath = None;
        self.search.update(cx, |search, cx| search.clean(window, cx));
        self.layers.clear();
        if !same {
            self.highlight = None;
            self.list_scroll = Self::new_list_scroll(PagedView::List, cx);
        }
        self.rebuild_items();
        self.load_list(self.key(), false, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Shows Google Chat: every account's spaces (None) or one account's.
    pub fn select_chat(&mut self, account: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_panes(cx);
        self.close_drawer(cx);
        self.chat_view = Some(account.clone());
        self.context_menu = None;
        self.tag_editor = None;
        self.hovered_row = None;
        self.chat.update(cx, |chat, cx| chat.show(account, window, cx));
        cx.notify();
    }

    /// Shows the calendar.
    pub fn select_calendar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.update(cx, |chat, cx| {
            chat.close_video_lightbox(window, cx);
        });
        if self.chat_view.take().is_some() {
            self.chat.update(cx, |chat, cx| chat.hide(cx));
        }
        self.close_drawer(cx);
        self.calendar_view = true;
        self.context_menu = None;
        self.tag_editor = None;
        self.hovered_row = None;
        self.calendar.update(cx, |calendar, cx| calendar.show(window, cx));
        cx.notify();
    }

    pub(super) fn on_search_event(
        &mut self,
        search: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::PressEnter { secondary: false, .. } => {
                let text = search.read(cx).value().trim().to_owned();
                if text.is_empty() {
                    self.end_search(cx);
                } else {
                    self.start_search(text.into(), self.source.clone(), cx);
                }
                window.focus(&self.focus, cx);
            }
            InputEvent::Change => {
                if search.read(cx).value().is_empty() && self.query.is_some() {
                    self.end_search(cx);
                }
            }
            _ => return,
        }
        cx.notify();
    }

    /// Mail searches `query` over `source` on a layer over the list. The list it lies over keeps
    /// its own lines under it (MS-343): the list on screen as it is, else (another source)
    /// `source`'s, read anew.
    fn start_search(&mut self, query: SharedString, source: Source, cx: &mut Context<Self>) {
        self.leave_panes(cx);
        let fresh = if self.query.is_none() && self.source == source {
            self.beneath = Some(Beneath {
                source: source.clone(),
                items: std::mem::take(&mut self.items),
                scroll: std::mem::replace(&mut self.list_scroll, Self::new_list_scroll(PagedView::List, cx)),
                highlight: self.highlight.take(),
            });
            false
        } else if self.beneath.as_ref().is_some_and(|beneath| beneath.source == source) {
            false
        } else {
            self.beneath =
                Some(Beneath { source: source.clone(), items: Vec::new(), scroll: Self::new_list_scroll(PagedView::List, cx), highlight: None });
            true
        };
        self.source = source;
        self.query = Some(query);
        self.layers.clear();
        self.push_layer(Layer::Search, true);
        self.highlight = None;
        self.list_scroll = Self::new_list_scroll(PagedView::List, cx);
        self.drawn_rows.clear();
        self.rebuild_items();
        self.load_list(self.key(), false, cx);
        if fresh && let Some(beneath) = self.beneath.as_ref().map(Beneath::key) {
            self.load_list(beneath, false, cx);
        }
    }

    /// The mail exchanged with `address`, from Chat's direct message with them (MS-331): mail
    /// searches every account for it, the address in the search field, as if typed there; Esc
    /// ends it as any search.
    pub fn search_mail_with(&mut self, address: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.context_menu = None;
        self.hovered_row = None;
        let source = match self.source {
            Source::Mailbox { .. } => Source::Unified(MailboxRole::Inbox),
            ref source => source.clone(),
        };
        self.search.update(cx, |search, cx| search.set_value(address.clone(), window, cx));
        self.start_search(address, source, cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Esc in the search field clears it, ends the search and gives the keys back to the list.
    pub fn cancel_search(&mut self, _: &Escape, window: &mut Window, cx: &mut Context<Self>) {
        window.cancel_touch_momentum();
        self.search.update(cx, |search, cx| search.clean(window, cx));
        self.compact_search = false;
        self.end_search(cx);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// The search's layer goes and the list beneath it is the list on screen again, as it lay.
    fn end_search(&mut self, cx: &mut Context<Self>) {
        if self.query.take().is_some() {
            self.compact_search = false;
            self.layers.retain(|layer| !matches!(layer, Layer::Search));
            match self.beneath.take() {
                Some(beneath) => {
                    self.items = beneath.items;
                    self.list_scroll = beneath.scroll;
                    self.highlight = beneath.highlight;
                }
                None => {
                    self.highlight = None;
                    self.list_scroll = Self::new_list_scroll(PagedView::List, cx);
                }
            }
            self.rebuild_items();
            self.load_list(self.key(), false, cx);
        }
    }

    /// Returns keyboard focus to whichever top-level pane is shown (Mail, Chat, or Calendar).
    pub fn focus_active_pane(&self, window: &mut Window, cx: &mut App) {
        if self.chat_view.is_some() {
            window.focus(&self.chat.focus_handle(cx), cx);
        } else if self.calendar_view {
            window.focus(&self.calendar.focus_handle(cx), cx);
        } else {
            window.focus(&self.focus, cx);
        }
    }

    pub fn focus_search(&mut self, _: &FocusSearch, window: &mut Window, cx: &mut Context<Self>) {
        if !self.mail_in_view()
            || window
                .context_stack()
                .iter()
                .any(|ctx| ctx.contains("Compose") || ctx.contains("ReplyBox") || ctx.contains(TAG_EDITOR_CONTEXT))
        {
            return;
        }
        let focus = self.search.focus_handle(cx);
        window.focus(&focus, cx);
        self.search.update(cx, |search, cx| search.select_all(window, cx));
    }

    pub fn refresh(&mut self, _: &Refresh, _: &mut Window, cx: &mut Context<Self>) {
        // The engine syncs every account; its change events reload the lists as mail comes in.
        self.background(cx, engine().refresh(), |this, result, cx| {
            if let Err(error) = result {
                this.show_toast(format!("Couldn't refresh: {error}"), cx);
            }
        });
        self.load_list(self.key(), true, cx);
    }

    /// The list the keyboard moves in: the open bundle's, else the main one. Each line is an id
    /// and the row's index in its list view.
    pub(super) fn active_lines(&self) -> (Vec<(String, usize)>, bool) {
        match self.open_bundle() {
            Some(BundleKind::Mail(category)) => {
                let (Some(bundle), Some(list)) = (self.bundle_members(category), self.list()) else {
                    return (Vec::new(), true);
                };
                let lines = bundle
                    .members
                    .iter()
                    .enumerate()
                    .map(|(row, &ix)| (list.conversations[ix].id.clone(), row))
                    .collect();
                return (lines, true);
            }
            Some(BundleKind::Chat) => {
                let Some(bundle) = self.chat_bundle() else { return (Vec::new(), true) };
                return (bundle.spaces.iter().enumerate().map(|(row, space)| (space.row_id(), row)).collect(), true);
            }
            None => {}
        }
        let lines = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(position, item)| match item {
                Item::Section(_) | Item::Waiting(_) | Item::More => None,
                _ => Some((self.item_id(item), position)),
            })
            .collect();
        (lines, false)
    }

    pub fn item_id(&self, item: &Item) -> String {
        line_id(item).to_string()
    }

    pub fn open_bundle(&self) -> Option<BundleKind> {
        self.live_layers().rev().find_map(|l| match l {
            Layer::Bundle(kind) => Some(*kind),
            Layer::Reader(_) | Layer::Search => None,
        })
    }

    /// The mail bundle lying over the list.
    pub fn open_bundle_members(&self) -> Option<Rc<Bundle>> {
        match self.open_bundle()? {
            BundleKind::Mail(category) => self.bundle_members(category),
            BundleKind::Chat => None,
        }
    }

    /// `category`'s bundle in the list, also while its page slides off (MS-289).
    pub fn bundle_members(&self, category: Category) -> Option<Rc<Bundle>> {
        self.items.iter().find_map(|item| match item {
            Item::Bundle(bundle) if bundle.category == category => Some(bundle.clone()),
            _ => None,
        })
    }

    /// The Chat bundle in the list, also while its page slides off (MS-330).
    pub fn chat_bundle(&self) -> Option<Rc<ChatBundle>> {
        self.items.iter().find_map(|item| match item {
            Item::Chat(bundle) => Some(bundle.clone()),
            _ => None,
        })
    }

    /// The layers that stay: all but one sliding off after a back, bottom to top.
    pub fn live_layers(&self) -> impl DoubleEndedIterator<Item = &Layer> {
        let closing = self.closing().then(|| self.slide_layer.clone()).flatten();
        self.layers.iter().filter(move |layer| closing.as_ref() != Some(&layer.id()))
    }

    /// Where the layer `slide` belongs to lies in `layers`.
    pub fn sliding(&self) -> Option<usize> {
        let id = self.slide_layer.as_ref()?;
        self.layers.iter().position(|layer| &layer.id() == id)
    }

    /// A layer is sliding off and goes when it arrives.
    pub fn closing(&self) -> bool {
        matches!(self.slide, Slide::Settle { back: true, .. }) && self.sliding().is_some()
    }

    /// The conversation beside the list is the layer sliding off.
    pub fn closing_reader(&self) -> bool {
        self.closing() && matches!(self.sliding().map(|index| &self.layers[index]), Some(Layer::Reader(_)))
    }

    pub fn reader(&self) -> Option<&Conversation> {
        match self.live_layers().next_back() {
            Some(Layer::Reader(conversation)) => Some(conversation),
            _ => None,
        }
    }

    /// Lays a layer over the others; `animate` slides it in from the right. A bundle goes under a
    /// conversation open beside the list, which stays open over it (MS-307).
    fn push_layer(&mut self, layer: Layer, animate: bool) {
        self.finish_closing();
        let at = match layer {
            Layer::Bundle(_) | Layer::Search => {
                self.layers.iter().position(|layer| matches!(layer, Layer::Reader(_))).unwrap_or(self.layers.len())
            }
            Layer::Reader(_) => self.layers.len(),
        };
        self.slide_layer = Some(layer.id());
        self.slide = if animate { Slide::opening() } else { Slide::Rest };
        self.layers.insert(at, layer);
    }

    /// A layer still sliding off goes now, so what follows acts on what stays.
    fn finish_closing(&mut self) {
        if self.closing() {
            if let Some(index) = self.sliding() {
                self.layers.remove(index);
            }
            self.slide = Slide::Rest;
            self.slide_layer = None;
        }
    }

    /// How far layer `index` travels between in and out, as last laid out: beside the list, the
    /// conversation the room it takes and a bundle under it the list's island; otherwise the list
    /// island's width.
    pub fn travel(&self, index: usize) -> f32 {
        match (self.beside, &self.layers[index]) {
            (Some(beside), Layer::Reader(_)) => beside.travel,
            (Some(beside), Layer::Bundle(_) | Layer::Search)
                if self.layers[index..].iter().any(|l| matches!(l, Layer::Reader(_))) =>
            {
                beside.list
            }
            _ => self.content_width,
        }
    }

    /// How far right of its place the sliding layer sits now, without advancing anything.
    fn current_offset(&self) -> f32 {
        self.sliding().map_or(0., |index| self.slide.offset(self.travel(index)))
    }

    /// Which layer slides, and how far right of its place it sits, called while rendering with
    /// the layout's widths (`content_width`, `beside`): advances the slide, asks for the next
    /// frame while it moves, and drops a layer that slid off.
    pub fn slide_offset(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<(usize, f32)> {
        if self.layers.is_empty() {
            self.slide = Slide::Rest;
            self.slide_layer = None;
            return None;
        }
        let index = match self.sliding() {
            Some(index) => index,
            None => {
                self.slide_layer = self.layers.last().map(Layer::id);
                self.slide = Slide::Rest;
                self.layers.len() - 1
            }
        };
        let travel = self.travel(index);
        match self.slide.advance(travel, window, cx) {
            Some(offset) => Some((index, offset)),
            None => {
                let removed = self.layers.remove(index);
                if matches!(removed, Layer::Search) {
                    self.search.update(cx, |search, cx| search.clean(window, cx));
                    self.end_search(cx);
                }
                self.slide_layer = self.layers.last().map(Layer::id);
                self.layers.last().map(|_| (self.layers.len() - 1, 0.))
            }
        }
    }

    /// A scroll event in the content area (`at`, from its top left; `None` when an overlay over
    /// it covers the pointer), in the capture phase: true when the back swipe took it. A swipe
    /// closes the layer under the fingers (MS-299, MS-319).
    pub fn peek_swipe(&self, event: &ScrollEvent, at: Option<Point<Pixels>>) -> Step {
        if event.touch_phase == TouchPhase::Started {
            *self.gesture_layer.borrow_mut() = at.and_then(|at| self.layer_under(f32::from(at.x)));
        }
        let can_start = self.gesture_layer.borrow().is_some() && self.context_menu.is_none();
        self.swipe.feed(event, can_start)
    }

    /// The layer a gesture at `x` (from the content area's left) closes (MS-299, MS-281).
    fn layer_under(&self, x: f32) -> Option<SharedString> {
        let live: Vec<&Layer> = self.live_layers().collect();
        let readers: Vec<bool> = live.iter().map(|layer| matches!(layer, Layer::Reader(_))).collect();
        let beside = self.beside.map(|beside| (beside.list, beside.edge));
        gesture_target(&readers, beside, x).map(|index| live[index].id())
    }

    /// A single left press on layer `layer` at `at`: a sideways drag from there closes it, the
    /// layer under the pointer, whichever lies on top (MS-266, MS-299).
    pub fn press_layer(&mut self, layer: &SharedString, at: Point<Pixels>) {
        let live = self.live_layers().any(|live| &live.id() == layer);
        *self.gesture_layer.borrow_mut() = live.then(|| layer.clone());
        self.drag.press(at, live && self.context_menu.is_none());
    }

    /// The mouse after a press on a layer, in the capture phase: true when the drag took it.
    pub fn feed_drag(&mut self, pointer: Pointer, cx: &mut Context<Self>) -> bool {
        let step = self.drag.feed(pointer);
        self.follow(step, cx)
    }

    /// The gesture's layer follows a swipe's or a drag's step: true when the gesture took the event.
    pub fn follow(&mut self, step: Step, cx: &mut Context<Self>) -> bool {
        let moves = !matches!(step, Step::Pass | Step::Consume);
        if matches!(step, Step::Drag(_)) {
            let gesture_layer = self.gesture_layer.borrow().clone();
            if self.slide_layer != gesture_layer {
                self.finish_closing();
                self.slide_layer = gesture_layer;
            }
        }
        let Some(index) = self.sliding() else { return !matches!(step, Step::Pass) };
        let took = self.slide.follow(step, self.travel(index));
        if moves {
            cx.notify();
        }
        took
    }

    pub fn toggle_expanded(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        if !self.expanded.remove(key) {
            self.expanded.insert(key.clone());
        }
        cx.notify();
    }

    /// Whether the sidebar shows, rather than the rail.
    pub fn sidebar_shown(&self) -> bool {
        self.sidebar_open && (!self.sidebar_folded || self.sidebar_beside_compose)
    }

    /// Opened while the docked compose column folds it, the sidebar stays beside the column.
    pub fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        if self.chat_view.is_some() && self.chat.read(cx).has_video_lightbox() {
            return;
        }
        if self.sidebar_shown() {
            self.sidebar_open = false;
            self.sidebar_beside_compose = false;
        } else {
            self.sidebar_open = true;
            self.sidebar_beside_compose = self.sidebar_folded;
        }
        cx.notify();
    }

    pub fn open_drawer(&mut self, cx: &mut Context<Self>) {
        self.drawer_slide.open(self.drawer_width);
        cx.notify();
    }

    pub fn close_drawer(&mut self, cx: &mut Context<Self>) {
        if self.drawer_slide.is_open() {
            self.drawer_slide.close(self.drawer_width);
            cx.notify();
        }
    }

    pub fn close_drawer_immediate(&mut self) {
        self.drawer_slide = crate::swipe::DrawerSlide::Closed;
    }

    fn drawer_gesture_params(&self, at_x: Option<f32>) -> (bool, f32, Option<(f32, f32)>) {
        let width = self.drawer_width.max(1.0);
        if self.drawer_slide.is_visible() {
            let base = self.drawer_slide.offset(width);
            self.drawer_gesture_base.set(base);
            self.drawer_gesture_started_open.set(self.drawer_slide.is_open());
            let allowed_dir = if base >= -0.5 {
                -1.0
            } else if base <= -width + 0.5 {
                1.0
            } else {
                0.0
            };
            (true, allowed_dir, Some((-width - base, -base)))
        } else if self.drawer_edge_open_allowed
            && at_x.is_some_and(|x| x <= crate::design::compact::DRAWER_EDGE_SLOP)
        {
            self.drawer_gesture_base.set(-width);
            self.drawer_gesture_started_open.set(false);
            (true, 1.0, Some((0.0, width)))
        } else {
            (false, 0.0, None)
        }
    }

    /// Scroll/touch swipe capture for the compact navigation drawer (MS-439): drags the open
    /// drawer closed on a leftward swipe, or opens it from the left edge on a rightward swipe.
    pub fn peek_drawer_swipe(&self, event: &ScrollEvent, at: Option<Point<Pixels>>) -> Step {
        let (can_start, allowed_dir, bounds) = if event.touch_phase == TouchPhase::Started {
            let at_x = at.map(|p| f32::from(p.x));
            if at.is_some() { self.drawer_gesture_params(at_x) } else { (false, 0.0, None) }
        } else {
            (false, 0.0, None)
        };
        self.drawer_swipe.feed_bounded(event, can_start, allowed_dir, bounds)
    }

    /// Applies a drawer swipe or drag step to `drawer_slide`.
    pub fn follow_drawer(&mut self, step: Step, cx: &mut Context<Self>) -> bool {
        let moves = !matches!(step, Step::Pass | Step::Consume);
        let took = self.drawer_slide.follow(
            step,
            self.drawer_gesture_base.get(),
            self.drawer_width,
            self.drawer_gesture_started_open.get(),
        );
        if moves {
            cx.notify();
        }
        took
    }

    /// Starts a potential mouse drag on the visible drawer panel or backdrop scrim.
    pub fn press_drawer(&mut self, at: Point<Pixels>) {
        let (can_start, allowed_dir, bounds) = self.drawer_gesture_params(Some(f32::from(at.x)));
        self.drawer_drag.press_bounded(at, can_start, allowed_dir, bounds);
    }

    /// Starts a potential left-edge mouse drag to open the drawer when closed.
    pub fn press_drawer_edge(&mut self, at: Point<Pixels>) {
        if self.drawer_slide.is_visible() {
            return;
        }
        let (can_start, allowed_dir, bounds) = self.drawer_gesture_params(Some(f32::from(at.x)));
        if can_start {
            self.drawer_drag.press_bounded(at, true, allowed_dir, bounds);
        }
    }

    /// Feeds mouse movement/release to the drawer drag recognizer.
    pub fn feed_drawer_drag(&mut self, pointer: Pointer, cx: &mut Context<Self>) -> bool {
        let step = self.drawer_drag.feed(pointer);
        self.follow_drawer(step, cx)
    }

    pub fn show_settings(
        &mut self,
        _: &crate::settings::ShowSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let use_inline =
            cfg!(target_os = "android") || f32::from(window.viewport_size().width) < crate::design::layout::COMPACT_WIDTH;
        if !use_inline {
            cx.propagate();
            return;
        }
        self.close_drawer_immediate();
        self.context_menu = None;
        self.tag_editor = None;
        let view = match self.settings.clone() {
            Some(existing) => existing,
            None => {
                let app = cx.entity().downgrade();
                let reload = app.clone();
                let close = app;
                let view = cx.new(|cx| {
                    crate::settings::Settings::new_inline(
                        move |cx| {
                            reload.update(cx, |app, cx| app.retry(cx)).ok();
                        },
                        move |window, cx| {
                            close.update(cx, |app, cx| {
                                app.close_settings(window, cx);
                            })
                            .ok();
                        },
                        window,
                        cx,
                    )
                });
                crate::settings::register_inline(&view, cx);
                self.settings = Some(view.clone());
                view
            }
        };
        let focus = view.read(cx).focus.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    pub fn close_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.settings.take().is_some() {
            window.cancel_touch_momentum();
            crate::settings::unregister_inline(cx);
            window.focus(&self.focus, cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    pub fn open_compact_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.compact_search = true;
        self.search.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    pub fn open_context_menu(
        &mut self,
        id: String,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A row outside the selection is acted on alone (MS-305).
        if self.selection().is_some_and(|selection| !selection.contains(&id)) {
            self.selection.clear();
        }
        let Some(menu) = self.build_context_menu(&id, window, cx) else { return };
        let dismissed = cx.subscribe_in(&menu, window, |this, menu, _: &DismissEvent, window, cx| {
            if this.context_menu.as_ref().is_some_and(|open| &open.menu == menu) {
                this.dismiss_menu(window, cx);
            }
        });
        menu.focus_handle(cx).focus(window, cx);
        self.context_menu = Some(ContextMenu { id, position, menu, _dismissed: dismissed });
        cx.notify();
    }

    pub fn dismiss_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.context_menu.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    /// ↑/↓: the highlight moves to the row before or after, alone (MS-305: it ends a selection).
    fn step(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_closing();
        self.clear_selection(cx);
        let (lines, in_bundle) = self.active_lines();
        if lines.is_empty() {
            return;
        }
        let current = if in_bundle { &self.bundle_highlight } else { &self.highlight };
        let position = current.as_ref().and_then(|id| lines.iter().position(|(line, _)| line == id));
        let target = match position {
            None => if delta > 0 { 0 } else { lines.len() - 1 },
            Some(at) => (at as isize + delta).clamp(0, lines.len() as isize - 1) as usize,
        };
        let (id, scroll_index) = lines[target].clone();
        let reading = self.reader().is_some();
        if in_bundle {
            self.bundle_highlight = Some(id.clone());
            self.bundle_scroll.scroll_to_reveal_item(scroll_index);
        } else {
            self.highlight = Some(id.clone());
            self.list_scroll.scroll_to_reveal_item(scroll_index);
        }
        // In the reader, the keys page through the conversations under it, in place.
        if reading && Some(target) != position {
            self.layers.pop();
            self.open_row(&id, false, window, cx);
        }
        cx.notify();
    }

    pub fn next(&mut self, _: &Next, window: &mut Window, cx: &mut Context<Self>) {
        self.step(1, window, cx);
    }

    pub fn previous(&mut self, _: &Previous, window: &mut Window, cx: &mut Context<Self>) {
        self.step(-1, window, cx);
    }

    pub fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        if self.reader().is_some() {
            return;
        }
        self.clear_selection(cx);
        let current = if self.open_bundle().is_some() { &self.bundle_highlight } else { &self.highlight };
        if let Some(id) = current.clone() {
            self.activate(&id, window, cx);
        }
    }

    /// Opens a row: a conversation in the reader, or a bundle over the list.
    pub fn activate(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_row(id, true, window, cx);
    }

    pub(super) fn open_row(&mut self, id: &str, animate: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.finish_closing();
        window.focus(&self.focus, cx);
        if id.starts_with("bundle:") {
            let Some(kind) = self.items.iter().find_map(|item| match item {
                Item::Bundle(bundle) if BundleKind::Mail(bundle.category).id() == id => Some(BundleKind::Mail(bundle.category)),
                Item::Chat(_) if BundleKind::Chat.id() == id => Some(BundleKind::Chat),
                _ => None,
            }) else {
                return;
            };
            // A conversation open beside the list stays open beside the bundle (MS-307), and its
            // row in the list stays the one picked.
            if self.reader().is_none() {
                self.highlight = Some(id.to_owned());
            }
            self.bundle_highlight = None;
            self.bundle_scroll = Self::new_list_scroll(PagedView::Bundle, cx);
            self.push_layer(Layer::Bundle(kind), animate);
            cx.notify();
            return;
        }
        // A space of the Chat bundle opens in Chat (MS-330).
        if id.starts_with("chat:") {
            let Some(space) = self.chat_bundle().and_then(|bundle| bundle.spaces.iter().find(|s| s.row_id() == id).cloned())
            else {
                return;
            };
            self.bundle_highlight = Some(id.to_owned());
            self.select_chat(None, window, cx);
            self.chat.update(cx, |chat, cx| chat.open_space(space.account, space.space, window, cx));
            return;
        }
        let Some(conversation) = self.list().and_then(|l| l.conversations.iter().find(|c| c.id == id)).cloned() else {
            return;
        };
        if let Some(kind) = self.open_bundle() {
            self.bundle_highlight = Some(id.to_owned());
            // The list under the bundle points at the bundle the open conversation is in.
            self.highlight = Some(kind.id());
        } else {
            self.highlight = Some(id.to_owned());
        }
        self.reader_scroll = ScrollHandle::new();
        self.reader_pin = ReaderPin::Opening;
        self.reader_top = ReaderTop::Top;
        self.hovered_message = None;
        self.load_thread(&conversation, false, cx);
        let unread = conversation.unread;
        // A conversation open beside the list gives way to this one in place.
        let replacing = matches!(self.layers.last(), Some(Layer::Reader(_)));
        if replacing {
            self.layers.pop();
        }
        self.push_layer(Layer::Reader(Box::new(conversation.clone())), animate && !replacing);
        // Loaded already: it opens where its messages say now.
        self.pin_opening(&conversation.id);
        if unread {
            self.set_unread(std::slice::from_ref(&conversation), false, cx);
        }
        cx.notify();
    }
    /// True when Chat is active and showing `account`'s `space`.
    pub fn is_viewing_chat_space(&self, account: &str, space: &str, cx: &App) -> bool {
        self.chat_view.is_some() && self.chat.read(cx).open_space_matches(account, space)
    }

    /// Opens a conversation tapped from an OS notification (MS-443), fetching it if not yet in the
    /// current list (e.g. on cold launch).
    pub fn open_notification_mail(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(window, cx);
        self.close_drawer(cx);
        self.leave_panes(cx);
        if self.list().is_some_and(|l| l.conversations.iter().any(|c| c.id == id)) {
            self.open_row(&id, false, window, cx);
            return;
        }
        self.select(Source::Unified(MailboxRole::Inbox), window, cx);
        let target_id = id.clone();
        self.background(
            cx,
            async move {
                let mut q = mailstream::ListQuery {
                    mailboxes: vec!["inbox".into()],
                    limit: 50,
                    cached: true,
                    ..Default::default()
                };
                if let Ok(listed) = engine().list(q.clone()).await
                    && let Some(found) = listed.conversations.into_iter().find(|c| c.id == target_id)
                {
                    return Some(Conversation::from(found));
                }
                q.cached = false;
                engine()
                    .list(q)
                    .await
                    .ok()
                    .and_then(|listed| listed.conversations.into_iter().find(|c| c.id == target_id))
                    .map(Conversation::from)
            },
            move |this, found, cx| {
                if let Some(conversation) = found {
                    this.highlight = Some(conversation.id.clone());
                    this.reader_scroll = ScrollHandle::new();
                    this.reader_pin = ReaderPin::Opening;
                    this.reader_top = ReaderTop::Top;
                    this.hovered_message = None;
                    this.load_thread(&conversation, false, cx);
                    let unread = conversation.unread;
                    if matches!(this.layers.last(), Some(Layer::Reader(_))) {
                        this.layers.pop();
                    }
                    this.push_layer(Layer::Reader(Box::new(conversation.clone())), false);
                    this.pin_opening(&conversation.id);
                    if unread {
                        this.set_unread(std::slice::from_ref(&conversation), false, cx);
                    }
                    cx.notify();
                }
            },
        );
    }

    /// Opens a Google Chat space tapped from an OS notification (MS-443).
    pub fn open_notification_chat(&mut self, account: String, space: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_settings(window, cx);
        self.select_chat(None, window, cx);
        self.chat.update(cx, |chat, cx| chat.open_space(account.into(), space.into(), window, cx));
    }

    /// Esc: ends a selection (MS-305), else the top layer goes, else the search.
    pub fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        window.cancel_touch_momentum();
        if let Some(settings) = &self.settings
            && settings.update(cx, |s, cx| s.go_back(window, cx))
        {
            return;
        }
        if self.close_settings(window, cx) {
            return;

        }
        if self.chat_view.is_some()
            && self.chat.update(cx, |chat, cx| chat.close_message_sheet(cx) || chat.close_video_lightbox(window, cx))
        {
            return;
        }
        if self.drawer_slide.is_open() {
            self.close_drawer(cx);
            return;
        }
        if self.clear_selection(cx) {
            return;
        }
        self.finish_closing();
        // No pointer: the top layer goes, whatever lies under the pointer (MS-299).
        if !self.layers.is_empty() {
            self.slide_off(self.layers.len() - 1);
        } else if self.query.is_some() {
            self.search.update(cx, |search, cx| search.clean(window, cx));
            self.end_search(cx);
        } else if self.compact_search {
            self.compact_search = false;
            self.search.update(cx, |search, cx| search.clean(window, cx));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Whether an in-app back target exists (used to register/unregister Android's
    /// `OnBackInvokedCallback` so the root inbox yields to native Back-to-Home preview, MS-449).
    pub fn has_back_target(&self, cx: &App) -> bool {
        let compose_open = {
            let column = self.compose.read(cx);
            column.docked() || column.floats()
        };
        if self.settings.is_some()
            || self.context_menu.is_some()
            || self.tag_editor.is_some()
            || compose_open
            || self.drawer_slide.is_open()
            || self.selection().is_some()
        {
            return true;
        }
        if self.chat_view.is_some() {
            return self.chat.read(cx).has_back_target();
        }
        if self.calendar_view {
            return self.calendar.read(cx).has_back_target();
        }
        self.live_layers().next().is_some()
            || self.query.is_some()
            || self.compact_search
            || self.reply.is_some()
    }

    /// Bridges Android 14+ `OnBackAnimationCallback` events (`Started`/`Progressed`/`Invoked`/
    /// `Cancelled`) directly into `swipe::Step` to drive live parallax/scrim on pages and the
    /// compact drawer, guaranteeing `Invoked` always commits exit even when `progress < 1/3` (MS-449).
    pub fn handle_predictive_back(
        &mut self,
        event: crate::swipe::PredictiveBackEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::swipe::PredictiveBackEvent;
        if matches!(event, PredictiveBackEvent::Started { .. } | PredictiveBackEvent::Invoked) {
            window.cancel_touch_momentum();
        }
        let compose_open = {
            let column = self.compose.read(cx);
            column.docked() || column.floats()
        };
        // Modal overlays without a horizontal page Slide dismiss directly on Invoked.
        if self.context_menu.is_some()
            || self.tag_editor.is_some()
            || self.settings.is_some()
            || compose_open
            || self.selection().is_some()
        {
            if matches!(event, PredictiveBackEvent::Invoked) {
                self.predictive_back.reset();
                self.predictive_back_drawer = false;
                if self.context_menu.is_some() {
                    self.dismiss_menu(window, cx);
                } else if self.tag_editor.take().is_some() {
                    window.focus(&self.focus, cx);
                    cx.notify();
                } else if compose_open {
                    self.compose.update(cx, |column, cx| {
                        column.close_active(window, cx);
                    });
                } else {
                    self.back(&Back, window, cx);
                }
            }
            return;
        }

        // Open compact navigation drawer follows predictive back smoothly.
        if self.drawer_slide.is_open() || self.predictive_back_drawer {
            let width = self.drawer_width.max(1.0);
            match event {
                PredictiveBackEvent::Started { progress, .. } => {
                    self.predictive_back_drawer = true;
                    self.drawer_gesture_base.set(0.0);
                    self.drawer_gesture_started_open.set(true);
                    let delta = -progress.clamp(0.0, 1.0) * width;
                    self.follow_drawer(Step::Drag(delta), cx);
                }
                PredictiveBackEvent::Progressed { progress, .. } => {
                    let delta = -progress.clamp(0.0, 1.0) * width;
                    self.follow_drawer(Step::Drag(delta), cx);
                }
                PredictiveBackEvent::Invoked => {
                    self.predictive_back_drawer = false;
                    let pos = self.drawer_slide.offset(width);
                    self.follow_drawer(Step::Commit { offset: pos }, cx);
                }
                PredictiveBackEvent::Cancelled => {
                    self.predictive_back_drawer = false;
                    let pos = self.drawer_slide.offset(width);
                    self.follow_drawer(Step::Cancel(pos), cx);
                }
            }
            return;
        }

        if self.chat_view.is_some() {
            self.chat.update(cx, |chat, cx| chat.handle_predictive_back(event, window, cx));
            return;
        }
        if self.calendar_view {
            self.calendar.update(cx, |cal, cx| cal.handle_predictive_back(event, window, cx));
            return;
        }

        // Mail layers (Reader / Bundle / Search): drive `Slide::follow` directly.
        if matches!(event, PredictiveBackEvent::Started { .. }) {
            self.finish_closing();
            *self.gesture_layer.borrow_mut() = self.layers.last().map(Layer::id);
        }
        if let Some(last_idx) = self.layers.len().checked_sub(1) {
            let travel = self.travel(last_idx).max(1.0);
            let step = self.predictive_back.feed(event, travel);
            self.follow(step, cx);
            return;
        }

        // Fallback for non-layered Mail states (inline compact search / query / reply box).
        if matches!(event, PredictiveBackEvent::Invoked) {
            self.predictive_back.reset();
            self.back(&Back, window, cx);
        } else if matches!(event, PredictiveBackEvent::Cancelled) {
            self.predictive_back.reset();
        }
    }

    /// The list's ‹ (its title row): the open bundle goes, a conversation beside the list staying
    /// open (MS-307); without a bundle, as Back.
    pub fn list_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.cancel_touch_momentum();
        self.finish_closing();
        let Some(index) = self.layers.iter().rposition(|layer| matches!(layer, Layer::Bundle(_) | Layer::Search)) else {
            return self.back(&Back, window, cx);
        };
        self.slide_off(index);
        window.focus(&self.focus, cx);
        cx.notify();
    }

    /// Layer `index` slides off to the right, like a swipe that went all the way, and closes.
    fn slide_off(&mut self, index: usize) {
        let travel = self.travel(index);
        if travel <= 0.0 {
            self.layers.remove(index);
            return;
        }
        let from = if self.sliding() == Some(index) { self.current_offset() } else { 0. };
        self.slide_layer = Some(self.layers[index].id());
        self.slide = Slide::settle(from, travel, true);
    }

    pub fn toggle_fold(&mut self, message: &str, cx: &mut Context<Self>) {
        self.reader_pin = ReaderPin::Free;
        if !self.unfolded.remove(message) {
            self.unfolded.insert(message.to_owned());
        }
        cx.notify();
    }

    /// Opens or closes a message's quoted history.
    pub fn toggle_quotes(&mut self, message: &str, cx: &mut Context<Self>) {
        self.reader_pin = ReaderPin::Free;
        if !self.quotes_open.remove(message) {
            self.quotes_open.insert(message.to_owned());
        }
        cx.notify();
    }

    /// Opens or closes a message's full headers.
    pub fn toggle_headers(&mut self, message: &str, cx: &mut Context<Self>) {
        self.reader_pin = ReaderPin::Free;
        if !self.headers_open.remove(message) {
            self.headers_open.insert(message.to_owned());
        }
        cx.notify();
    }

    /// Closes the open conversation, Chat's open space or new-chat form, or the calendar's open
    /// event (⌘W, MS-69); nothing else.
    pub fn close(&mut self, _: &Close, window: &mut Window, cx: &mut Context<Self>) {
        if window.context_stack().iter().any(|ctx| {
            ctx.contains("Input")
                || ctx.contains("Compose")
                || ctx.contains("ReplyBox")
                || ctx.contains("ChatComposer")
                || ctx.contains("EventEditor")
                || ctx.contains(TAG_EDITOR_CONTEXT)
        }) {
            return;
        }
        if self.chat_view.is_some() {
            self.chat.update(cx, |chat, cx| chat.close_space(window, cx));
        } else if self.calendar_view {
            self.calendar.update(cx, |calendar, cx| calendar.close_event(cx));
        } else if self.reader().is_some() {
            self.back(&Back, window, cx);
        }
    }
}

/// The layer a close gesture at `x` (from the content area's left) takes, of `readers` (the live
/// layers bottom to top, true for a conversation) with a conversation beside the list starting at
/// `edge` after a list island ending at `list` (MS-299, MS-281): over that conversation, it; over
/// the list's island (`x < list`), the bundle on it, or none; between them (the gap or a docked
/// compose column), none; otherwise (one pane, every layer covering the list's island) the top one.
fn gesture_target(readers: &[bool], beside: Option<(f32, f32)>, x: f32) -> Option<usize> {
    let top = readers.len().checked_sub(1)?;
    match beside {
        Some((list, edge)) if readers[top] => {
            if x >= edge {
                Some(top)
            } else if x < list {
                readers.iter().rposition(|reader| !reader)
            } else {
                None
            }
        }
        _ => Some(top),
    }
}

#[cfg(test)]
mod tests {
    use super::gesture_target;

    #[test]
    fn a_gesture_closes_the_layer_under_the_pointer() {
        // A bundle with a conversation beside the list (list ends at 388, conversation at 400).
        let bundle_and_reader = [false, true];
        assert_eq!(gesture_target(&bundle_and_reader, Some((388., 400.)), 120.), Some(0), "over the bundle");
        assert_eq!(gesture_target(&bundle_and_reader, Some((388., 400.)), 600.), Some(1), "over the conversation");
        assert_eq!(gesture_target(&bundle_and_reader, Some((388., 400.)), 394.), None, "over the gap");
        // With the compose column docked between them (list 388, column 400..700, reader 712).
        assert_eq!(gesture_target(&bundle_and_reader, Some((388., 712.)), 550.), None, "over the compose column");
        assert_eq!(gesture_target(&bundle_and_reader, Some((388., 712.)), 750.), Some(1), "over the conversation");
        // A conversation beside the bare list: over the list, nothing to close.
        assert_eq!(gesture_target(&[true], Some((388., 400.)), 120.), None);
        assert_eq!(gesture_target(&[true], Some((388., 400.)), 600.), Some(0));
        // A bundle alone, beside nothing.
        assert_eq!(gesture_target(&[false], None, 120.), Some(0));
        // One pane: the conversation covers the bundle and the list.
        assert_eq!(gesture_target(&bundle_and_reader, None, 120.), Some(1));
        assert_eq!(gesture_target(&[], Some((388., 400.)), 120.), None);
    }
}
