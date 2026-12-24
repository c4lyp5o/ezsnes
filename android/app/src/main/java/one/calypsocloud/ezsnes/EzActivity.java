package one.calypsocloud.ezsnes;

import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.provider.OpenableColumns;
import android.text.InputType;
import android.view.Display;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.window.OnBackInvokedDispatcher;

import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * The emulator runs in native code (Rust, libezsnes_android.so). This class
 * only adds what native code cannot do itself: full screen, the system file
 * picker for choosing ROMs, and a dialog to type or paste a cheat code into.
 * Native code calls {@link #openRom()} or {@link #askCheat} and polls
 * {@link #takePicked()} or {@link #takeCheat()}, and polls {@link #takeBack()} for the Back
 * button (Android 13 and newer no longer send it as a key event).
 */
public class EzActivity extends NativeActivity {
    private static final int PICK_ROM = 1;
    /** Larger than any SNES ROM; anything bigger is not one. */
    private static final long MAX_ROM = 16L << 20;

    /** The picker's answer: a path, "" when cancelled, "!reason" on failure. */
    private volatile String picked;

    /** The cheat dialog's answer: "code\nname", or "" when cancelled. */
    private volatile String cheat;

    /** Back presses not yet seen by native code. */
    private final AtomicInteger backs = new AtomicInteger();

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        if (Build.VERSION.SDK_INT >= 28) {
            // Use the whole screen, notch or not.
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.layoutInDisplayCutoutMode = WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES;
            getWindow().setAttributes(lp);
        }
        preferEvenRefresh();
        immersive();
        if (Build.VERSION.SDK_INT >= 33) {
            // Back pauses the game or leaves a menu; native code decides,
            // and calls finish() when there is nothing to go back to.
            getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                    OnBackInvokedDispatcher.PRIORITY_DEFAULT, backs::incrementAndGet);
        }
    }

    /**
     * The game makes 60 frames a second, which a screen at 90 or 144 Hz cannot
     * show evenly. If this one has such rates, ask for its lowest multiple of 60.
     */
    @SuppressWarnings("deprecation")
    private void preferEvenRefresh() {
        Display display = getWindowManager().getDefaultDisplay();
        Display.Mode now = display.getMode();
        Display.Mode best = null;
        boolean uneven = false;
        for (Display.Mode m : display.getSupportedModes()) {
            if (m.getPhysicalWidth() != now.getPhysicalWidth() || m.getPhysicalHeight() != now.getPhysicalHeight()) {
                continue;
            }
            float times = m.getRefreshRate() / 60;
            if (Math.round(times) < 1 || Math.abs(times / Math.round(times) - 1) > 0.005f) {
                uneven = true;
            } else if (best == null || m.getRefreshRate() < best.getRefreshRate()) {
                best = m;
            }
        }
        if (uneven && best != null) {
            WindowManager.LayoutParams lp = getWindow().getAttributes();
            lp.preferredDisplayModeId = best.getModeId();
            getWindow().setAttributes(lp);
        }
    }

    /** Called from native code: whether Back was pressed since the last call. */
    public boolean takeBack() {
        return backs.getAndUpdate(n -> Math.max(0, n - 1)) > 0;
    }

    @Override
    public void onWindowFocusChanged(boolean focused) {
        super.onWindowFocusChanged(focused);
        if (focused) {
            immersive();
        }
    }

    /** Hide the status and navigation bars; a swipe brings them back briefly. */
    @SuppressWarnings("deprecation")
    private void immersive() {
        if (Build.VERSION.SDK_INT >= 30) {
            getWindow().setDecorFitsSystemWindows(false);
            WindowInsetsController c = getWindow().getInsetsController();
            if (c != null) {
                c.hide(WindowInsets.Type.systemBars());
                c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
            }
        } else {
            getWindow().getDecorView().setSystemUiVisibility(
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                            | View.SYSTEM_UI_FLAG_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                            | View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                            | View.SYSTEM_UI_FLAG_LAYOUT_STABLE);
        }
    }

    /** Called from native code: show the system file picker. */
    public void openRom() {
        runOnUiThread(() -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            // SNES ROMs have no registered type, so offer every file.
            i.setType("*/*");
            try {
                startActivityForResult(i, PICK_ROM);
            } catch (RuntimeException e) {
                picked = "!no file picker on this device";
            }
        });
    }

    /** Called from native code: ask for a cheat code and a name for it. */
    @SuppressWarnings("deprecation")
    public void askCheat(String code, String name) {
        runOnUiThread(() -> {
            AlertDialog.Builder dialog = new AlertDialog.Builder(
                    this, android.R.style.Theme_DeviceDefault_Dialog_Alert);
            EditText codeField = field(dialog, "Code: 7E0DBE63 or DD62-6D61", code);
            codeField.setInputType(InputType.TYPE_CLASS_TEXT
                    | InputType.TYPE_TEXT_FLAG_CAP_CHARACTERS | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
            EditText nameField = field(dialog, "Name, if you like", name);
            nameField.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES);
            LinearLayout fields = new LinearLayout(dialog.getContext());
            fields.setOrientation(LinearLayout.VERTICAL);
            int pad = Math.round(20 * getResources().getDisplayMetrics().density);
            fields.setPadding(pad, pad / 2, pad, 0);
            fields.addView(codeField);
            fields.addView(nameField);
            // Also when it comes back with a mistyped code: go on at its end.
            codeField.setSelection(codeField.length());
            codeField.requestFocus();
            AlertDialog shown = dialog.setTitle("Add a cheat code")
                    .setView(fields)
                    .setPositiveButton("Add", (d, which) -> cheat = line(codeField) + "\n" + line(nameField))
                    .setNegativeButton("Cancel", (d, which) -> cheat = "")
                    .setOnCancelListener(d -> cheat = "")
                    .create();
            shown.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE);
            shown.show();
        });
    }

    private static EditText field(AlertDialog.Builder dialog, String hint, String text) {
        EditText field = new EditText(dialog.getContext());
        field.setHint(hint);
        field.setText(text);
        field.setSingleLine();
        return field;
    }

    private static String line(EditText field) {
        return field.getText().toString().replace('\n', ' ');
    }

    /** Called from native code: the cheat dialog's answer once it has one, else null. */
    public String takeCheat() {
        String c = cheat;
        cheat = null;
        return c;
    }

    /** Called from native code: the picker's answer once it has one, else null. */
    public String takePicked() {
        String p = picked;
        picked = null;
        return p;
    }

    @Override
    @SuppressWarnings("deprecation")
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request != PICK_ROM) {
            return;
        }
        Uri uri = data == null ? null : data.getData();
        if (result != RESULT_OK || uri == null) {
            picked = "";
            return;
        }
        // Copying can take a moment on slow storage: not on the UI thread.
        new Thread(() -> picked = copy(uri)).start();
    }

    /** Copy the chosen file into the app's ROM folder; returns its path. */
    private String copy(Uri uri) {
        File dir = new File(getFilesDir(), "roms");
        if (!dir.isDirectory() && !dir.mkdirs()) {
            return "!cannot create " + dir;
        }
        File out = new File(dir, displayName(uri));
        try (InputStream in = getContentResolver().openInputStream(uri);
             OutputStream os = new FileOutputStream(out)) {
            if (in == null) {
                throw new IOException("cannot read the file");
            }
            byte[] buf = new byte[1 << 16];
            long total = 0;
            int n;
            while ((n = in.read(buf)) > 0) {
                total += n;
                if (total > MAX_ROM) {
                    throw new IOException("too large for a SNES ROM");
                }
                os.write(buf, 0, n);
            }
        } catch (IOException | RuntimeException e) {
            //noinspection ResultOfMethodCallIgnored
            out.delete();
            return "!" + e.getMessage();
        }
        return out.getAbsolutePath();
    }

    /** The file's own name, made safe to store under. */
    private String displayName(Uri uri) {
        String name = null;
        try (Cursor c = getContentResolver().query(
                uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                name = c.getString(0);
            }
        } catch (RuntimeException ignored) {
            // Fall back to a generic name below.
        }
        if (name == null || name.isEmpty()) {
            name = "game.sfc";
        }
        name = name.replaceAll("[\\\\/:*?\"<>|\\x00-\\x1f]", "_");
        if (name.startsWith(".")) {
            name = "_" + name;
        }
        String lower = name.toLowerCase(Locale.ROOT);
        if (!lower.endsWith(".sfc") && !lower.endsWith(".smc") && !lower.endsWith(".zip")) {
            name += ".sfc";
        }
        return name;
    }
}
