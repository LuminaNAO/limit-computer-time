#include <gtk/gtk.h>
#include <gtk-layer-shell/gtk-layer-shell.h>

static gboolean update_timer(GtkLabel *label, gpointer user_data) {
    static int seconds = 0;
    seconds++;
    char buf[16];
    snprintf(buf, sizeof(buf), "%02d:%02d:%02d",
             seconds / 3600,
             (seconds % 3600) / 60,
             seconds % 60);
    gtk_label_set_text(label, buf);
    return G_SOURCE_CONTINUE;
}

static gboolean on_draw(GtkWidget *widget, cairo_t *cr, gpointer user_data) {
    // Do not fill background -> fully transparent
    return FALSE;
}

int main(int argc, char *argv[]) {
    gtk_init(&argc, &argv);

    GtkWindow *window = GTK_WINDOW(gtk_window_new(GTK_WINDOW_TOPLEVEL));
    gtk_window_set_decorated(window, FALSE);
    gtk_window_set_resizable(window, FALSE);

    GtkWidget *label = gtk_label_new("00:00:00");

    // Reduced font size (36px)
    PangoFontDescription *font = pango_font_description_from_string("monospace 36");
    gtk_widget_modify_font(label, font);
    pango_font_description_free(font);

    gtk_container_add(GTK_CONTAINER(window), label);

    // Transparent background: consume draw event
    g_signal_connect(window, "draw", G_CALLBACK(on_draw), NULL);

    gtk_layer_init_for_window(window);
    gtk_layer_set_layer(window, GTK_LAYER_SHELL_LAYER_OVERLAY);
    gtk_layer_set_anchor(window, GTK_LAYER_SHELL_EDGE_TOP, TRUE);
    gtk_layer_set_anchor(window, GTK_LAYER_SHELL_EDGE_LEFT, TRUE);

    // Position at 75% from left (approximate)
    GdkScreen *screen = gtk_widget_get_screen(GTK_WIDGET(window));
    gint width = gdk_screen_get_width(screen);
    gint margin_left = (width * 75) / 100 - 100;
    gtk_layer_set_margin(window, GTK_LAYER_SHELL_EDGE_LEFT, margin_left);
    gtk_layer_set_margin(window, GTK_LAYER_SHELL_EDGE_TOP, 10);

    gtk_layer_set_exclusive_zone(window, -1);
    gtk_layer_set_keyboard_interactivity(window, FALSE);

    gtk_widget_show_all(GTK_WIDGET(window));

    g_timeout_add(1000, (GSourceFunc)update_timer, label);

    gtk_main();
    return 0;
}
