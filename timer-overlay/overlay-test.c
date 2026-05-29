#include <gtk/gtk.h>
#include <gtk-layer-shell/gtk-layer-shell.h>

static gboolean update_timer(GtkLabel *label, gpointer user_data) {
    static int seconds = 0;
    seconds++;
    char buf[32];
    snprintf(buf, sizeof(buf), "Time: %02d:%02d:%02d",
             seconds / 3600,
             (seconds % 3600) / 60,
             seconds % 60);
    gtk_label_set_text(label, buf);
    return G_SOURCE_CONTINUE;
}

int main(int argc, char *argv[]) {
    gtk_init(&argc, &argv);

    // Create window
    GtkWindow *window = GTK_WINDOW(gtk_window_new(GTK_WINDOW_TOPLEVEL));
    gtk_window_set_decorated(window, FALSE);
    gtk_window_set_resizable(window, FALSE);

    // Create label
    GtkWidget *label = gtk_label_new("Time: 00:00:00");

    gtk_container_add(GTK_CONTAINER(window), label);

    // Use gtk-layer-shell
    gtk_layer_init_for_window(window);
    gtk_layer_set_layer(window, GTK_LAYER_SHELL_LAYER_OVERLAY);
    gtk_layer_set_anchor(window, GTK_LAYER_SHELL_EDGE_TOP, TRUE);
    gtk_layer_set_anchor(window, GTK_LAYER_SHELL_EDGE_RIGHT, TRUE);
    gtk_layer_set_exclusive_zone(window, -1);
    gtk_layer_set_keyboard_interactivity(window, FALSE);

    // Show
    gtk_widget_show_all(GTK_WIDGET(window));

    // Timer
    g_timeout_add(1000, (GSourceFunc)update_timer, label);

    gtk_main();
    return 0;
}
