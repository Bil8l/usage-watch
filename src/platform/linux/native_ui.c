// Native Linux GTK3 + WebKit2GTK + dlopen AppIndicator3/Ayatana + GtkStatusIcon fallback
// Compiled by build.rs via cc with pkg-config gtk+-3.0 webkit2gtk-4.1 (or 4.0).

#include <gtk/gtk.h>
#include <webkit2/webkit2.h>
#include <dlfcn.h>
#include <math.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

extern bool uw_rust_get_asset(
    const char *path,
    const char **out_mime,
    const uint8_t **out_data,
    size_t *out_len
);
extern void uw_rust_run_ui_task(void *task_ptr);

typedef struct {
    int32_t x;
    int32_t y;
    int32_t width;
    int32_t height;
} UWDipRect;

typedef struct {
    bool window_visible;
    bool pinned;
    const char *updater_status;
    const char *latest_version;
    bool can_auto_update;
} UWTrayMenuQuery;

typedef void (*UWWebMessageCb)(void *ctx, const char *json_str);
typedef void (*UWReadyCb)(void *ctx);
typedef void (*UWProcessFailedCb)(void *ctx, int32_t kind);
typedef void (*UWTrayCmdCb)(void *ctx, int32_t cmd_id);
typedef void (*UWBoundsChangedCb)(void *ctx, UWDipRect rect);
typedef void (*UWVisibilityChangedCb)(void *ctx, bool visible);
typedef void (*UWQueryTrayCb)(void *ctx, UWTrayMenuQuery *out_state);
typedef void (*UWBeforeQuitCb)(void *ctx);

typedef struct {
    void *ctx;
    UWWebMessageCb on_web_message;
    UWReadyCb on_ready;
    UWProcessFailedCb on_process_failed;
    UWTrayCmdCb on_tray_command;
    UWBoundsChangedCb on_bounds_changed;
    UWVisibilityChangedCb on_visibility_changed;
    UWQueryTrayCb on_query_tray_state;
    UWBeforeQuitCb on_before_quit;
} UWLinuxCallbacks;

enum {
    UW_CMD_TOGGLE_WINDOW = 1,
    UW_CMD_TOGGLE_PIN = 2,
    UW_CMD_SNAP_TR = 3,
    UW_CMD_SNAP_BR = 4,
    UW_CMD_SNAP_TL = 5,
    UW_CMD_SNAP_BL = 6,
    UW_CMD_REFRESH = 7,
    UW_CMD_DISCOVER_ACP = 8,
    UW_CMD_UPDATE_ACTION = 9,
    UW_CMD_CHECK_UPDATES = 10,
    UW_CMD_QUIT = 11,
};

static const int32_t UW_MIN_WIDTH = 240;
static const int32_t UW_MIN_HEIGHT = 96;
static const int32_t UW_MARGIN = 14;

// Dynamically-loaded AppIndicator3 / AyatanaAppIndicator3 symbols
typedef void *(*FnAppIndNew)(const char *id, const char *icon_name, int category);
typedef void (*FnAppIndSetStatus)(void *ind, int status);
typedef void (*FnAppIndSetMenu)(void *ind, GtkMenu *menu);
typedef void (*FnAppIndSetIconFull)(void *ind, const char *icon_name, const char *icon_desc);
typedef void (*FnAppIndSetTitle)(void *ind, const char *title);

typedef struct {
    bool loaded;
    FnAppIndNew ind_new;
    FnAppIndSetStatus set_status;
    FnAppIndSetMenu set_menu;
    FnAppIndSetIconFull set_icon_full;
    FnAppIndSetTitle set_title;
} AppIndApi;

static AppIndApi g_appind = {0};
static bool g_appind_checked = false;
static bool g_gtk_initialized = false;

static void ensure_gtk_init(void) {
    if (!g_gtk_initialized) {
        // Match usage-watch.desktop on Wayland and the WM_CLASS on X11.
        g_set_prgname("usage-watch");
        g_set_application_name("Usage Watch");
        // GTK3 needs XWayland for absolute positioning, corner snapping and
        // keep-above on Plasma. Respect explicit backend choices and pure Wayland.
        const char *desktop = g_getenv("XDG_CURRENT_DESKTOP");
        if (!g_getenv("GDK_BACKEND") && g_getenv("DISPLAY") &&
            g_getenv("WAYLAND_DISPLAY") && desktop && strstr(desktop, "KDE")) {
            gdk_set_allowed_backends("x11,wayland");
        }
        // Avoid corrupted gradient scanlines on older Intel GPUs under XWayland.
        if (g_getenv("DISPLAY") && g_getenv("WAYLAND_DISPLAY")) {
            g_setenv("WEBKIT_DISABLE_DMABUF_RENDERER", "1", FALSE);
        }
        int argc = 0;
        char **argv = NULL;
        gtk_init_check(&argc, &argv);
        g_gtk_initialized = true;
    }
}

static void load_appindicator(void) {
    if (g_appind_checked) return;
    g_appind_checked = true;
    const char *libs[] = {
        "libayatana-appindicator3.so.1",
        "libappindicator3.so.1",
        NULL
    };
    void *h = NULL;
    for (int i = 0; libs[i]; i++) {
        h = dlopen(libs[i], RTLD_LAZY);
        if (h) break;
    }
    if (!h) return;

    g_appind.ind_new = (FnAppIndNew)dlsym(h, "app_indicator_new");
    g_appind.set_status = (FnAppIndSetStatus)dlsym(h, "app_indicator_set_status");
    g_appind.set_menu = (FnAppIndSetMenu)dlsym(h, "app_indicator_set_menu");
    g_appind.set_icon_full = (FnAppIndSetIconFull)dlsym(h, "app_indicator_set_icon_full");
    g_appind.set_title = (FnAppIndSetTitle)dlsym(h, "app_indicator_set_title");

    if (g_appind.ind_new && g_appind.set_status && g_appind.set_menu && g_appind.set_icon_full) {
        g_appind.loaded = true;
    }
}

typedef struct {
    GtkWidget *window;
    GtkWidget *webview;
    void *app_indicator;
    void *status_icon; // GtkStatusIcon* fallback
    GtkWidget *tray_menu;
    char *tray_icon_file;
    UWLinuxCallbacks callbacks;
    bool is_light;
    bool is_quitting;
    bool last_visible;
    int vertical_anchor; // 0=none, 1=top, 2=bottom
    int64_t prog_resize_until_us;
    guint resize_timer_id;
    guint save_bounds_timer_id;
    int64_t anim_start_us;
    double anim_duration_us;
    int32_t anim_start_y;
    int32_t anim_start_h;
    UWDipRect anim_target;
    int32_t last_x;
    int32_t last_y;
    int32_t last_w;
    int32_t last_h;
} UWLinuxWindow;

static UWDipRect monitor_workarea_for_rect(UWDipRect r) {
    ensure_gtk_init();
    GdkDisplay *disp = gdk_display_get_default();
    if (!disp) return (UWDipRect){0, 0, 1440, 900};
    int cx = r.x + r.width / 2;
    int cy = r.y + r.height / 2;
    GdkMonitor *mon = gdk_display_get_monitor_at_point(disp, cx, cy);
    if (!mon) mon = gdk_display_get_primary_monitor(disp);
    if (!mon && gdk_display_get_n_monitors(disp) > 0) {
        mon = gdk_display_get_monitor(disp, 0);
    }
    if (!mon) return (UWDipRect){0, 0, 1440, 900};
    GdkRectangle wa;
    gdk_monitor_get_workarea(mon, &wa);
    if (wa.width <= 0 || wa.height <= 0) {
        gdk_monitor_get_geometry(mon, &wa);
    }
    return (UWDipRect){wa.x, wa.y, wa.width, wa.height};
}

UWDipRect uw_linux_clamp_bounds(UWDipRect b) {
    UWDipRect wa = monitor_workarea_for_rect(b);
    int32_t max_w = wa.width - UW_MARGIN * 2;
    if (max_w < UW_MIN_WIDTH) max_w = UW_MIN_WIDTH;
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_h < UW_MIN_HEIGHT) max_h = UW_MIN_HEIGHT;

    int32_t w = b.width;
    if (w < UW_MIN_WIDTH) w = UW_MIN_WIDTH;
    if (w > max_w) w = max_w;

    int32_t h = b.height;
    if (h < UW_MIN_HEIGHT) h = UW_MIN_HEIGHT;
    if (h > max_h) h = max_h;

    int32_t min_x = wa.x;
    int32_t max_x = wa.x + wa.width - w;
    if (max_x < min_x) max_x = min_x;
    int32_t x = b.x;
    if (x < min_x) x = min_x;
    if (x > max_x) x = max_x;

    int32_t min_y = wa.y;
    int32_t max_y = wa.y + wa.height - h;
    if (max_y < min_y) max_y = min_y;
    int32_t y = b.y;
    if (y < min_y) y = min_y;
    if (y > max_y) y = max_y;

    return (UWDipRect){x, y, w, h};
}

bool uw_linux_is_bounds_visible(UWDipRect b) {
    ensure_gtk_init();
    GdkDisplay *disp = gdk_display_get_default();
    if (!disp) return true;
    int n = gdk_display_get_n_monitors(disp);
    for (int i = 0; i < n; i++) {
        GdkMonitor *mon = gdk_display_get_monitor(disp, i);
        GdkRectangle wa;
        gdk_monitor_get_workarea(mon, &wa);
        int32_t ix1 = b.x > wa.x ? b.x : wa.x;
        int32_t iy1 = b.y > wa.y ? b.y : wa.y;
        int32_t ix2 = (b.x + b.width) < (wa.x + wa.width) ? (b.x + b.width) : (wa.x + wa.width);
        int32_t iy2 = (b.y + b.height) < (wa.y + wa.height) ? (b.y + b.height) : (wa.y + wa.height);
        if ((ix2 - ix1) >= 60 && (iy2 - iy1) >= 40) {
            return true;
        }
    }
    return false;
}

UWDipRect uw_linux_default_corner_bounds(int32_t width, int32_t height, const char *corner) {
    ensure_gtk_init();
    GdkDisplay *disp = gdk_display_get_default();
    UWDipRect wa = {0, 0, 1440, 900};
    if (disp) {
        GdkMonitor *mon = gdk_display_get_primary_monitor(disp);
        if (!mon && gdk_display_get_n_monitors(disp) > 0) {
            mon = gdk_display_get_monitor(disp, 0);
        }
        if (mon) {
            GdkRectangle r;
            gdk_monitor_get_workarea(mon, &r);
            if (r.width > 0 && r.height > 0) {
                wa = (UWDipRect){r.x, r.y, r.width, r.height};
            }
        }
    }
    int32_t w = width < UW_MIN_WIDTH ? UW_MIN_WIDTH : width;
    int32_t h = height < UW_MIN_HEIGHT ? UW_MIN_HEIGHT : height;
    int32_t max_w = wa.width - UW_MARGIN * 2;
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_w > UW_MIN_WIDTH && w > max_w) w = max_w;
    if (max_h > UW_MIN_HEIGHT && h > max_h) h = max_h;

    int32_t x = wa.x + wa.width - w - UW_MARGIN;
    int32_t y = wa.y + UW_MARGIN;
    if (corner) {
        if (strcmp(corner, "top-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + UW_MARGIN;
        } else if (strcmp(corner, "bottom-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + wa.height - h - UW_MARGIN;
        } else if (strcmp(corner, "bottom-right") == 0) {
            x = wa.x + wa.width - w - UW_MARGIN;
            y = wa.y + wa.height - h - UW_MARGIN;
        }
    }
    return uw_linux_clamp_bounds((UWDipRect){x, y, w, h});
}

static void notify_visibility(UWLinuxWindow *w, bool visible) {
    if (w->last_visible != visible) {
        w->last_visible = visible;
        if (w->callbacks.on_visibility_changed) {
            w->callbacks.on_visibility_changed(w->callbacks.ctx, visible);
        }
    }
}

static void cancel_resize_anim(UWLinuxWindow *w) {
    if (w->resize_timer_id != 0) {
        g_source_remove(w->resize_timer_id);
        w->resize_timer_id = 0;
    }
}

static UWDipRect current_bounds(UWLinuxWindow *w) {
    gint x = w->last_x, y = w->last_y, width = w->last_w, height = w->last_h;
    gtk_window_get_position(GTK_WINDOW(w->window), &x, &y);
    gtk_window_get_size(GTK_WINDOW(w->window), &width, &height);
    if (width < UW_MIN_WIDTH) width = w->last_w;
    if (height < UW_MIN_HEIGHT) height = w->last_h;
    return (UWDipRect){x, y, width, height};
}

static void apply_bounds(UWLinuxWindow *w, UWDipRect b) {
    w->last_x = b.x;
    w->last_y = b.y;
    w->last_w = b.width;
    w->last_h = b.height;
    gtk_window_move(GTK_WINDOW(w->window), b.x, b.y);
    gtk_window_resize(GTK_WINDOW(w->window), b.width, b.height);
}

// Forward declaration
static void rebuild_tray_menu(UWLinuxWindow *w);

static void on_menu_item_activate(GtkMenuItem *item, gpointer user_data) {
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    int32_t cmd = GPOINTER_TO_INT(g_object_get_data(G_OBJECT(item), "uw-cmd"));
    if (cmd > 0 && w->callbacks.on_tray_command) {
        w->callbacks.on_tray_command(w->callbacks.ctx, cmd);
    }
}

static void rebuild_tray_menu(UWLinuxWindow *w) {
    UWTrayMenuQuery st = { gtk_widget_get_visible(w->window) ? true : false, true, "idle", NULL, false };
    if (w->callbacks.on_query_tray_state) {
        w->callbacks.on_query_tray_state(w->callbacks.ctx, &st);
    }

    GtkWidget *menu = gtk_menu_new();

    GtkWidget *toggle = gtk_menu_item_new_with_label(st.window_visible ? "Hide Window" : "Show Window");
    g_object_set_data(G_OBJECT(toggle), "uw-cmd", GINT_TO_POINTER(UW_CMD_TOGGLE_WINDOW));
    g_signal_connect(toggle, "activate", G_CALLBACK(on_menu_item_activate), w);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), toggle);

    GtkWidget *pin = gtk_check_menu_item_new_with_label("Pin on Top");
    gtk_check_menu_item_set_active(GTK_CHECK_MENU_ITEM(pin), st.pinned ? TRUE : FALSE);
    g_object_set_data(G_OBJECT(pin), "uw-cmd", GINT_TO_POINTER(UW_CMD_TOGGLE_PIN));
    g_signal_connect(pin, "activate", G_CALLBACK(on_menu_item_activate), w);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), pin);

    GtkWidget *snap_parent = gtk_menu_item_new_with_label("Snap to Corner");
    GtkWidget *snap_sub = gtk_menu_new();
    struct { const char *label; int cmd; } corners[4] = {
        { "Top Right", UW_CMD_SNAP_TR },
        { "Bottom Right", UW_CMD_SNAP_BR },
        { "Top Left", UW_CMD_SNAP_TL },
        { "Bottom Left", UW_CMD_SNAP_BL },
    };
    for (int i = 0; i < 4; i++) {
        GtkWidget *ci = gtk_menu_item_new_with_label(corners[i].label);
        g_object_set_data(G_OBJECT(ci), "uw-cmd", GINT_TO_POINTER(corners[i].cmd));
        g_signal_connect(ci, "activate", G_CALLBACK(on_menu_item_activate), w);
        gtk_menu_shell_append(GTK_MENU_SHELL(snap_sub), ci);
    }
    gtk_menu_item_set_submenu(GTK_MENU_ITEM(snap_parent), snap_sub);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), snap_parent);

    gtk_menu_shell_append(GTK_MENU_SHELL(menu), gtk_separator_menu_item_new());

    GtkWidget *ref = gtk_menu_item_new_with_label("Refresh Now");
    g_object_set_data(G_OBJECT(ref), "uw-cmd", GINT_TO_POINTER(UW_CMD_REFRESH));
    g_signal_connect(ref, "activate", G_CALLBACK(on_menu_item_activate), w);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), ref);

    GtkWidget *acp = gtk_menu_item_new_with_label("Discover Agents (ACP)");
    g_object_set_data(G_OBJECT(acp), "uw-cmd", GINT_TO_POINTER(UW_CMD_DISCOVER_ACP));
    g_signal_connect(acp, "activate", G_CALLBACK(on_menu_item_activate), w);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), acp);

    const char *uStatus = st.updater_status ? st.updater_status : "idle";
    if (strcmp(uStatus, "available") == 0 && st.latest_version && st.latest_version[0] != '\0') {
        char buf[128];
        snprintf(buf, sizeof(buf), "Update to v%s…", st.latest_version);
        GtkWidget *upd = gtk_menu_item_new_with_label(buf);
        g_object_set_data(G_OBJECT(upd), "uw-cmd", GINT_TO_POINTER(UW_CMD_UPDATE_ACTION));
        g_signal_connect(upd, "activate", G_CALLBACK(on_menu_item_activate), w);
        gtk_menu_shell_append(GTK_MENU_SHELL(menu), upd);
    } else {
        bool checking = strcmp(uStatus, "checking") == 0;
        bool busy = checking || strcmp(uStatus, "downloading") == 0 || strcmp(uStatus, "applying") == 0;
        GtkWidget *chk = gtk_menu_item_new_with_label(
            checking ? "Checking for Updates…" : "Check for Updates"
        );
        gtk_widget_set_sensitive(chk, busy ? FALSE : TRUE);
        g_object_set_data(G_OBJECT(chk), "uw-cmd", GINT_TO_POINTER(UW_CMD_CHECK_UPDATES));
        g_signal_connect(chk, "activate", G_CALLBACK(on_menu_item_activate), w);
        gtk_menu_shell_append(GTK_MENU_SHELL(menu), chk);
    }

    gtk_menu_shell_append(GTK_MENU_SHELL(menu), gtk_separator_menu_item_new());

    GtkWidget *quit = gtk_menu_item_new_with_label("Quit Usage Watch");
    g_object_set_data(G_OBJECT(quit), "uw-cmd", GINT_TO_POINTER(UW_CMD_QUIT));
    g_signal_connect(quit, "activate", G_CALLBACK(on_menu_item_activate), w);
    gtk_menu_shell_append(GTK_MENU_SHELL(menu), quit);

    gtk_widget_show_all(menu);

    if (w->tray_menu) {
        gtk_widget_destroy(w->tray_menu);
    }
    w->tray_menu = menu;

    if (w->app_indicator && g_appind.loaded) {
        g_appind.set_menu(w->app_indicator, GTK_MENU(menu));
    }
}

G_GNUC_BEGIN_IGNORE_DEPRECATIONS
static void on_status_icon_activate(GtkStatusIcon *icon, gpointer user_data) {
    (void)icon;
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    if (w->callbacks.on_tray_command) {
        w->callbacks.on_tray_command(w->callbacks.ctx, UW_CMD_TOGGLE_WINDOW);
    }
}

static void on_status_icon_popup(GtkStatusIcon *icon, guint button, guint activate_time, gpointer user_data) {
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    rebuild_tray_menu(w);
    if (w->tray_menu) {
        gtk_menu_popup(
            GTK_MENU(w->tray_menu),
            NULL,
            NULL,
            gtk_status_icon_position_menu,
            icon,
            button,
            activate_time
        );
    }
}
G_GNUC_END_IGNORE_DEPRECATIONS

static GdkPixbuf *pixbuf_from_rgba_copy(const uint8_t *rgba, int32_t size) {
    if (!rgba || size <= 0) return NULL;
    size_t len = (size_t)size * (size_t)size * 4;
    guchar *copy = (guchar *)g_malloc(len);
    memcpy(copy, rgba, len);
    return gdk_pixbuf_new_from_data(
        copy,
        GDK_COLORSPACE_RGB,
        TRUE,
        8,
        size,
        size,
        size * 4,
        (GdkPixbufDestroyNotify)g_free,
        NULL
    );
}

static void on_uri_scheme_request(WebKitURISchemeRequest *request, gpointer user_data) {
    (void)user_data;
    const char *path = webkit_uri_scheme_request_get_path(request);
    if (!path || path[0] == '\0' || strcmp(path, "/") == 0) {
        path = "/index.html";
    }
    const char *mime = NULL;
    const uint8_t *data = NULL;
    size_t len = 0;
    if (uw_rust_get_asset(path, &mime, &data, &len) && data != NULL) {
        void *copy = g_malloc(len > 0 ? len : 1);
        if (len > 0) memcpy(copy, data, len);
        GInputStream *stream = g_memory_input_stream_new_from_data(copy, (gssize)len, g_free);
        webkit_uri_scheme_request_finish(
            request,
            stream,
            (gint64)len,
            mime ? mime : "application/octet-stream"
        );
        g_object_unref(stream);
    } else {
        GError *err = g_error_new_literal(g_quark_from_static_string("uw"), 404, "Not Found");
        webkit_uri_scheme_request_finish_error(request, err);
        g_error_free(err);
    }
}

static void on_script_message(
    WebKitUserContentManager *mgr,
    WebKitJavascriptResult *js_result,
    gpointer user_data
) {
    (void)mgr;
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    if (!w || !w->callbacks.on_web_message || !js_result) return;
    JSCValue *val = webkit_javascript_result_get_js_value(js_result);
    if (val && jsc_value_is_string(val)) {
        gchar *str = jsc_value_to_string(val);
        if (str) {
            w->callbacks.on_web_message(w->callbacks.ctx, str);
            g_free(str);
        }
    }
}

static void on_load_changed(WebKitWebView *wv, WebKitLoadEvent ev, gpointer user_data) {
    (void)wv;
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    if (ev == WEBKIT_LOAD_FINISHED && w->callbacks.on_ready) {
        w->callbacks.on_ready(w->callbacks.ctx);
    }
}

static void open_url_linux(const char *url) {
    if (!url) return;
    if (g_str_has_prefix(url, "https://") || g_str_has_prefix(url, "http://")) {
        g_app_info_launch_default_for_uri(url, NULL, NULL);
    }
}

static gboolean on_decide_policy(
    WebKitWebView *wv,
    WebKitPolicyDecision *decision,
    WebKitPolicyDecisionType type,
    gpointer user_data
) {
    (void)wv;
    (void)user_data;
    if (type == WEBKIT_POLICY_DECISION_TYPE_NAVIGATION_ACTION ||
        type == WEBKIT_POLICY_DECISION_TYPE_NEW_WINDOW_ACTION) {
        WebKitNavigationPolicyDecision *nav = WEBKIT_NAVIGATION_POLICY_DECISION(decision);
        WebKitNavigationAction *action = webkit_navigation_policy_decision_get_navigation_action(nav);
        WebKitURIRequest *req = webkit_navigation_action_get_request(action);
        const char *uri = webkit_uri_request_get_uri(req);
        if (uri && !strcmp(uri, "usagewatch://app/donate")) {
            webkit_policy_decision_ignore(decision);
            GtkWidget *popup = gtk_window_new(GTK_WINDOW_TOPLEVEL);
            gtk_window_set_title(GTK_WINDOW(popup), "Buy me a coffee - Ko-fi");
            gtk_window_set_default_size(GTK_WINDOW(popup), 400, 510);
            gtk_window_set_transient_for(GTK_WINDOW(popup), GTK_WINDOW(((UWLinuxWindow *)user_data)->window));
            gtk_window_set_destroy_with_parent(GTK_WINDOW(popup), TRUE);
            GtkWidget *checkout = webkit_web_view_new();
            webkit_web_view_set_zoom_level(WEBKIT_WEB_VIEW(checkout), 0.88);
            gtk_container_add(GTK_CONTAINER(popup), checkout);
            webkit_web_view_load_uri(WEBKIT_WEB_VIEW(checkout), "https://ko-fi.com/bil8l/?hidefeed=true&widget=true&embed=true");
            gtk_widget_show_all(popup);
            return TRUE;
        }
        if (uri && g_str_has_prefix(uri, "usagewatch://")) {
            webkit_policy_decision_use(decision);
            return TRUE;
        }
        if (uri) {
            open_url_linux(uri);
        }
        webkit_policy_decision_ignore(decision);
        return TRUE;
    }
    return FALSE;
}

static GtkWidget *on_create_webview(
    WebKitWebView *wv,
    WebKitNavigationAction *action,
    gpointer user_data
) {
    (void)wv;
    (void)user_data;
    WebKitURIRequest *req = webkit_navigation_action_get_request(action);
    const char *uri = webkit_uri_request_get_uri(req);
    if (uri) {
        open_url_linux(uri);
    }
    return NULL;
}

static void on_web_process_terminated(
    WebKitWebView *wv,
    WebKitWebProcessTerminationReason reason,
    gpointer user_data
) {
    (void)wv;
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    if (w->callbacks.on_process_failed) {
        w->callbacks.on_process_failed(w->callbacks.ctx, (int32_t)reason);
    }
}

static gboolean flush_save_bounds_cb(gpointer user_data) {
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    w->save_bounds_timer_id = 0;
    if (g_get_monotonic_time() < w->prog_resize_until_us) {
        return G_SOURCE_REMOVE;
    }
    UWDipRect cur = current_bounds(w);
    UWDipRect wa = monitor_workarea_for_rect(cur);
    int32_t dist_top = cur.y - wa.y;
    int32_t dist_bot = (wa.y + wa.height) - (cur.y + cur.height);
    w->vertical_anchor = (dist_bot < dist_top) ? 2 : 1;
    if (w->callbacks.on_bounds_changed) {
        w->callbacks.on_bounds_changed(w->callbacks.ctx, cur);
    }
    return G_SOURCE_REMOVE;
}

static gboolean on_configure_event(GtkWidget *widget, GdkEventConfigure *ev, gpointer user_data) {
    (void)widget;
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    w->last_x = ev->x;
    w->last_y = ev->y;
    w->last_w = ev->width;
    w->last_h = ev->height;
    if (g_get_monotonic_time() >= w->prog_resize_until_us) {
        if (w->save_bounds_timer_id != 0) {
            g_source_remove(w->save_bounds_timer_id);
        }
        w->save_bounds_timer_id = g_timeout_add(350, flush_save_bounds_cb, w);
    }
    return FALSE;
}

static gboolean on_delete_event(GtkWidget *widget, GdkEvent *ev, gpointer user_data) {
    (void)widget;
    (void)ev;
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    if (!w->is_quitting) {
        gtk_widget_hide(w->window);
        notify_visibility(w, false);
        rebuild_tray_menu(w);
        return TRUE;
    }
    return FALSE;
}

static gboolean idle_run_task_cb(gpointer user_data) {
    uw_rust_run_ui_task(user_data);
    return G_SOURCE_REMOVE;
}

static gboolean step_resize_anim_cb(gpointer user_data) {
    UWLinuxWindow *w = (UWLinuxWindow *)user_data;
    int64_t now = g_get_monotonic_time();
    double t = (double)(now - w->anim_start_us) / w->anim_duration_us;
    if (t > 1.0) t = 1.0;
    double ease = 1.0 - pow(1.0 - t, 3.0);
    int32_t y = w->anim_start_y + (int32_t)llround((double)(w->anim_target.y - w->anim_start_y) * ease);
    int32_t h = w->anim_start_h + (int32_t)llround((double)(w->anim_target.height - w->anim_start_h) * ease);
    w->prog_resize_until_us = g_get_monotonic_time() + 180000;
    apply_bounds(w, (UWDipRect){w->anim_target.x, y, w->anim_target.width, h});
    if (t >= 1.0) {
        w->resize_timer_id = 0;
        w->prog_resize_until_us = g_get_monotonic_time() + 180000;
        if (w->callbacks.on_bounds_changed) {
            w->callbacks.on_bounds_changed(w->callbacks.ctx, w->anim_target);
        }
        return G_SOURCE_REMOVE;
    }
    return G_SOURCE_CONTINUE;
}

// ---------------------------------------------------------------------------
// C FFI Exports called from Rust (`src/platform/linux/window.rs`)
// ---------------------------------------------------------------------------

void *uw_linux_create_window(
    UWDipRect bounds,
    bool pinned,
    double opacity,
    bool is_light,
    bool devtools,
    const char *preload_js,
    const uint8_t *initial_icon_rgba,
    int32_t icon_px_size,
    const char *initial_tray_png_path,
    UWLinuxCallbacks callbacks
) {
    ensure_gtk_init();
    load_appindicator();

    UWLinuxWindow *w = (UWLinuxWindow *)calloc(1, sizeof(UWLinuxWindow));
    if (!w) return NULL;
    w->callbacks = callbacks;
    w->is_light = is_light;

    UWDipRect clamped = uw_linux_clamp_bounds(bounds);
    w->last_x = clamped.x;
    w->last_y = clamped.y;
    w->last_w = clamped.width;
    w->last_h = clamped.height;

    GtkWidget *win = gtk_window_new(GTK_WINDOW_TOPLEVEL);
    gtk_window_set_icon_name(GTK_WINDOW(win), "usage-watch");
    gtk_window_set_title(GTK_WINDOW(win), "Usage Watch");
    gtk_window_set_decorated(GTK_WINDOW(win), FALSE);
    gtk_window_set_resizable(GTK_WINDOW(win), TRUE);
    gtk_window_set_keep_above(GTK_WINDOW(win), pinned ? TRUE : FALSE);
    gtk_window_set_default_size(GTK_WINDOW(win), clamped.width, clamped.height);
    gtk_window_move(GTK_WINDOW(win), clamped.x, clamped.y);
    gtk_widget_set_size_request(win, UW_MIN_WIDTH, UW_MIN_HEIGHT);

    GdkScreen *screen = gtk_widget_get_screen(win);
    GdkVisual *visual = gdk_screen_get_rgba_visual(screen);
    if (visual && gdk_screen_is_composited(screen)) {
        gtk_widget_set_visual(win, visual);
    }
    gtk_widget_set_app_paintable(win, TRUE);

    double op = opacity < 0.2 ? 0.2 : (opacity > 1.0 ? 1.0 : opacity);
    gtk_widget_set_opacity(win, op);

    GdkPixbuf *app_pb = pixbuf_from_rgba_copy(initial_icon_rgba, icon_px_size);
    if (app_pb) {
        gtk_window_set_icon(GTK_WINDOW(win), app_pb);
    }

    w->window = win;

    // Configure WebKit2GTK custom asset scheme
    WebKitWebContext *web_ctx = webkit_web_context_get_default();
    static bool scheme_registered = false;
    if (!scheme_registered) {
        webkit_web_context_register_uri_scheme(web_ctx, "usagewatch", on_uri_scheme_request, NULL, NULL);
        WebKitSecurityManager *sec = webkit_web_context_get_security_manager(web_ctx);
        if (sec) {
            webkit_security_manager_register_uri_scheme_as_secure(sec, "usagewatch");
            webkit_security_manager_register_uri_scheme_as_cors_enabled(sec, "usagewatch");
        }
        scheme_registered = true;
    }

    WebKitUserContentManager *ucm = webkit_user_content_manager_new();
    if (preload_js) {
        WebKitUserScript *script = webkit_user_script_new(
            preload_js,
            WEBKIT_USER_CONTENT_INJECT_TOP_FRAME,
            WEBKIT_USER_SCRIPT_INJECT_AT_DOCUMENT_START,
            NULL,
            NULL
        );
        webkit_user_content_manager_add_script(ucm, script);
        webkit_user_script_unref(script);
    }
    g_signal_connect(ucm, "script-message-received::usageWatch", G_CALLBACK(on_script_message), w);
    webkit_user_content_manager_register_script_message_handler(ucm, "usageWatch");

    GtkWidget *wv = webkit_web_view_new_with_user_content_manager(ucm);
    WebKitSettings *settings = webkit_web_view_get_settings(WEBKIT_WEB_VIEW(wv));
    webkit_settings_set_enable_developer_extras(settings, devtools ? TRUE : FALSE);
    webkit_settings_set_enable_smooth_scrolling(settings, TRUE);

    GdkRGBA bg = is_light
        ? (GdkRGBA){0xEF/255.0, 0xF2/255.0, 0xF6/255.0, 1.0}
        : (GdkRGBA){0x0E/255.0, 0x10/255.0, 0x14/255.0, 1.0};
    webkit_web_view_set_background_color(WEBKIT_WEB_VIEW(wv), &bg);

    g_signal_connect(wv, "load-changed", G_CALLBACK(on_load_changed), w);
    g_signal_connect(wv, "decide-policy", G_CALLBACK(on_decide_policy), w);
    g_signal_connect(wv, "create", G_CALLBACK(on_create_webview), w);
    g_signal_connect(wv, "web-process-terminated", G_CALLBACK(on_web_process_terminated), w);

    gtk_container_add(GTK_CONTAINER(win), wv);
    w->webview = wv;

    g_signal_connect(win, "configure-event", G_CALLBACK(on_configure_event), w);
    g_signal_connect(win, "delete-event", G_CALLBACK(on_delete_event), w);

    // Tray icon: prefer AppIndicator3/Ayatana, fall back to GtkStatusIcon
    if (g_appind.loaded && initial_tray_png_path && initial_tray_png_path[0] != '\0') {
        w->tray_icon_file = strdup(initial_tray_png_path);
        // APP_INDICATOR_CATEGORY_APPLICATION_STATUS = 0, APP_INDICATOR_STATUS_ACTIVE = 1
        w->app_indicator = g_appind.ind_new("usage-watch", initial_tray_png_path, 0);
        if (w->app_indicator) {
            g_appind.set_status(w->app_indicator, 1);
            g_appind.set_icon_full(w->app_indicator, initial_tray_png_path, "Usage Watch");
            if (g_appind.set_title) {
                g_appind.set_title(w->app_indicator, "Usage Watch");
            }
            rebuild_tray_menu(w);
        }
    } else if (app_pb) {
G_GNUC_BEGIN_IGNORE_DEPRECATIONS
        GtkStatusIcon *si = gtk_status_icon_new_from_pixbuf(app_pb);
        gtk_status_icon_set_tooltip_text(si, "Usage Watch");
        gtk_status_icon_set_visible(si, TRUE);
        g_signal_connect(si, "activate", G_CALLBACK(on_status_icon_activate), w);
        g_signal_connect(si, "popup-menu", G_CALLBACK(on_status_icon_popup), w);
        w->status_icon = si;
G_GNUC_END_IGNORE_DEPRECATIONS
    }

    if (app_pb) {
        g_object_unref(app_pb);
    }

    webkit_web_view_load_uri(WEBKIT_WEB_VIEW(wv), "usagewatch://app/index.html");
    return w;
}

void uw_linux_post_ui_task(void *task_ptr) {
    g_idle_add(idle_run_task_cb, task_ptr);
}

void uw_linux_show_and_focus(void *handle) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    gtk_widget_show_all(w->window);
    gtk_window_deiconify(GTK_WINDOW(w->window));
    gtk_window_present(GTK_WINDOW(w->window));
    notify_visibility(w, true);
    rebuild_tray_menu(w);
}

void uw_linux_hide(void *handle) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    gtk_widget_hide(w->window);
    notify_visibility(w, false);
    rebuild_tray_menu(w);
}

bool uw_linux_is_visible(void *handle) {
    if (!handle) return false;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    return gtk_widget_get_visible(w->window) ? true : false;
}

void uw_linux_set_pinned(void *handle, bool pinned) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    gtk_window_set_keep_above(GTK_WINDOW(w->window), pinned ? TRUE : FALSE);
    rebuild_tray_menu(w);
}

void uw_linux_set_opacity(void *handle, double opacity) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    double op = opacity < 0.2 ? 0.2 : (opacity > 1.0 ? 1.0 : opacity);
    gtk_widget_set_opacity(w->window, op);
}

void uw_linux_set_theme_bg(void *handle, bool is_light) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    w->is_light = is_light;
    GdkRGBA bg = is_light
        ? (GdkRGBA){0xEF/255.0, 0xF2/255.0, 0xF6/255.0, 1.0}
        : (GdkRGBA){0x0E/255.0, 0x10/255.0, 0x14/255.0, 1.0};
    webkit_web_view_set_background_color(WEBKIT_WEB_VIEW(w->webview), &bg);
}

void uw_linux_snap_corner(void *handle, const char *corner) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    cancel_resize_anim(w);
    UWDipRect cur = current_bounds(w);
    UWDipRect wa = monitor_workarea_for_rect(cur);
    int32_t max_w = wa.width - UW_MARGIN * 2;
    if (max_w < UW_MIN_WIDTH) max_w = UW_MIN_WIDTH;
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_h < UW_MIN_HEIGHT) max_h = UW_MIN_HEIGHT;
    int32_t width = cur.width < max_w ? cur.width : max_w;
    int32_t height = cur.height < max_h ? cur.height : max_h;

    int32_t x = wa.x + wa.width - width - UW_MARGIN;
    int32_t y = wa.y + UW_MARGIN;
    int anchor = 1;
    if (corner) {
        if (strcmp(corner, "top-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + UW_MARGIN;
            anchor = 1;
        } else if (strcmp(corner, "bottom-left") == 0) {
            x = wa.x + UW_MARGIN;
            y = wa.y + wa.height - height - UW_MARGIN;
            anchor = 2;
        } else if (strcmp(corner, "bottom-right") == 0) {
            x = wa.x + wa.width - width - UW_MARGIN;
            y = wa.y + wa.height - height - UW_MARGIN;
            anchor = 2;
        }
    }
    w->vertical_anchor = anchor;
    UWDipRect next = uw_linux_clamp_bounds((UWDipRect){x, y, width, height});
    w->prog_resize_until_us = g_get_monotonic_time() + 250000;
    apply_bounds(w, next);
    if (w->callbacks.on_bounds_changed) {
        w->callbacks.on_bounds_changed(w->callbacks.ctx, next);
    }
}

void uw_linux_fit_height(void *handle, int32_t desired, bool is_auto, bool instant, bool auto_fit_enabled) {
    if (!handle) return;
    if (is_auto && !auto_fit_enabled) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    UWDipRect cur = current_bounds(w);
    UWDipRect wa = monitor_workarea_for_rect(cur);
    int32_t max_h = wa.height - UW_MARGIN * 2;
    if (max_h < UW_MIN_HEIGHT) max_h = UW_MIN_HEIGHT;
    int32_t next_h = desired;
    if (next_h < UW_MIN_HEIGHT) next_h = UW_MIN_HEIGHT;
    if (next_h > max_h) next_h = max_h;

    if (w->resize_timer_id != 0 && w->anim_target.height == next_h && w->anim_target.width == cur.width && !instant) {
        return;
    }
    cancel_resize_anim(w);
    if (abs(next_h - cur.height) < 2) return;

    if (w->vertical_anchor == 0) {
        int32_t dist_top = cur.y - wa.y;
        int32_t dist_bot = (wa.y + wa.height) - (cur.y + cur.height);
        w->vertical_anchor = (dist_bot < dist_top) ? 2 : 1;
    }
    int32_t next_y = (w->vertical_anchor == 2) ? (cur.y + cur.height - next_h) : cur.y;
    UWDipRect target = uw_linux_clamp_bounds((UWDipRect){cur.x, next_y, cur.width, next_h});

    double dur_us = abs(next_h - cur.height) > 160 ? 180000.0 : 135000.0;
    int32_t dy = target.y - cur.y;
    int32_t dh = target.height - cur.height;
    w->prog_resize_until_us = g_get_monotonic_time() + (int64_t)dur_us + 220000;

    if (instant || !gtk_widget_get_visible(w->window) || (abs(dh) <= 10 && abs(dy) <= 10)) {
        apply_bounds(w, target);
        if (w->callbacks.on_bounds_changed) {
            w->callbacks.on_bounds_changed(w->callbacks.ctx, target);
        }
        return;
    }

    w->anim_start_us = g_get_monotonic_time();
    w->anim_duration_us = dur_us;
    w->anim_start_y = cur.y;
    w->anim_start_h = cur.height;
    w->anim_target = target;
    w->resize_timer_id = g_timeout_add(16, step_resize_anim_cb, w);
}

void uw_linux_start_drag(void *handle) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    cancel_resize_anim(w);
    GdkDisplay *disp = gdk_display_get_default();
    if (!disp) return;
    GdkSeat *seat = gdk_display_get_default_seat(disp);
    GdkDevice *ptr = seat ? gdk_seat_get_pointer(seat) : NULL;
    gint rx = 0, ry = 0;
    if (ptr) {
        gdk_device_get_position(ptr, NULL, &rx, &ry);
    }
    gtk_window_begin_move_drag(GTK_WINDOW(w->window), 1, rx, ry, gtk_get_current_event_time());
}

void uw_linux_start_resize(void *handle, const char *edge) {
    if (!handle || !edge) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    GdkWindowEdge gedge;
    if (strcmp(edge, "n") == 0) gedge = GDK_WINDOW_EDGE_NORTH;
    else if (strcmp(edge, "s") == 0) gedge = GDK_WINDOW_EDGE_SOUTH;
    else if (strcmp(edge, "e") == 0) gedge = GDK_WINDOW_EDGE_EAST;
    else if (strcmp(edge, "w") == 0) gedge = GDK_WINDOW_EDGE_WEST;
    else if (strcmp(edge, "nw") == 0) gedge = GDK_WINDOW_EDGE_NORTH_WEST;
    else if (strcmp(edge, "ne") == 0) gedge = GDK_WINDOW_EDGE_NORTH_EAST;
    else if (strcmp(edge, "sw") == 0) gedge = GDK_WINDOW_EDGE_SOUTH_WEST;
    else if (strcmp(edge, "se") == 0) gedge = GDK_WINDOW_EDGE_SOUTH_EAST;
    else return;

    cancel_resize_anim(w);
    GdkDisplay *disp = gdk_display_get_default();
    if (!disp) return;
    GdkSeat *seat = gdk_display_get_default_seat(disp);
    GdkDevice *ptr = seat ? gdk_seat_get_pointer(seat) : NULL;
    gint rx = 0, ry = 0;
    if (ptr) {
        gdk_device_get_position(ptr, NULL, &rx, &ry);
    }
    gtk_window_begin_resize_drag(
        GTK_WINDOW(w->window),
        gedge,
        1,
        rx,
        ry,
        gtk_get_current_event_time()
    );
}

void uw_linux_update_tray(
    void *handle,
    const uint8_t *rgba,
    int32_t px_size,
    const char *png_path,
    const char *tooltip
) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;

    if (w->app_indicator && g_appind.loaded) {
        if (png_path && png_path[0] != '\0') {
            if (w->tray_icon_file && strcmp(w->tray_icon_file, png_path) != 0) {
                unlink(w->tray_icon_file);
                free(w->tray_icon_file);
                w->tray_icon_file = strdup(png_path);
            }
            g_appind.set_icon_full(w->app_indicator, png_path, tooltip ? tooltip : "Usage Watch");
        }
        if (tooltip && g_appind.set_title) {
            g_appind.set_title(w->app_indicator, tooltip);
        }
        rebuild_tray_menu(w);
    } else if (w->status_icon) {
G_GNUC_BEGIN_IGNORE_DEPRECATIONS
        if (rgba && px_size > 0) {
            GdkPixbuf *pb = pixbuf_from_rgba_copy(rgba, px_size);
            if (pb) {
                gtk_status_icon_set_from_pixbuf(GTK_STATUS_ICON(w->status_icon), pb);
                g_object_unref(pb);
            }
        }
        if (tooltip) {
            gtk_status_icon_set_tooltip_text(GTK_STATUS_ICON(w->status_icon), tooltip);
        }
G_GNUC_END_IGNORE_DEPRECATIONS
    }
}

void uw_linux_post_web_json(void *handle, const char *json_str) {
    if (!handle || !json_str) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    gchar *js = g_strdup_printf("window.__uwReceive && window.__uwReceive(%s);", json_str);
#if WEBKIT_CHECK_VERSION(2, 40, 0)
    webkit_web_view_evaluate_javascript(WEBKIT_WEB_VIEW(w->webview), js, -1, NULL, NULL, NULL, NULL, NULL);
#else
    webkit_web_view_run_javascript(WEBKIT_WEB_VIEW(w->webview), js, NULL, NULL, NULL);
#endif
    g_free(js);
}

void uw_linux_reload_webview(void *handle) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    webkit_web_view_load_uri(WEBKIT_WEB_VIEW(w->webview), "usagewatch://app/index.html");
}

void uw_linux_quit(void *handle) {
    if (!handle) return;
    UWLinuxWindow *w = (UWLinuxWindow *)handle;
    if (w->is_quitting) return;
    w->is_quitting = true;
    cancel_resize_anim(w);
    if (w->save_bounds_timer_id != 0) {
        g_source_remove(w->save_bounds_timer_id);
        w->save_bounds_timer_id = 0;
    }
    if (w->callbacks.on_before_quit) {
        w->callbacks.on_before_quit(w->callbacks.ctx);
    }
    if (w->tray_icon_file) {
        unlink(w->tray_icon_file);
        free(w->tray_icon_file);
        w->tray_icon_file = NULL;
    }
    if (w->window) {
        gtk_widget_destroy(w->window);
        w->window = NULL;
    }
    gtk_main_quit();
}

void uw_linux_run_loop(void) {
    gtk_main();
}

void uw_linux_show_error_box(const char *title, const char *text) {
    ensure_gtk_init();
    GtkWidget *dlg = gtk_message_dialog_new(
        NULL,
        GTK_DIALOG_MODAL,
        GTK_MESSAGE_ERROR,
        GTK_BUTTONS_OK,
        "%s",
        title ? title : "Usage Watch"
    );
    if (text) {
        gtk_message_dialog_format_secondary_text(GTK_MESSAGE_DIALOG(dlg), "%s", text);
    }
    gtk_dialog_run(GTK_DIALOG(dlg));
    gtk_widget_destroy(dlg);
}
