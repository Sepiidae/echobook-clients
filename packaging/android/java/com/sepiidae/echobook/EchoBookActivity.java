// EchoBook's activity: NativeActivity (the app is libechobook_mobile.so) plus what NativeActivity
// can't do on its own. Rust calls the static methods below through JNI (apps/mobile/src/android.rs)
// and polls for results, so there are no native methods to register.
//
// * Insets: the system bars, display cutout and on-screen keyboard, so the UI stays clear of them
//   (the app draws edge to edge).
// * Opening files: the Storage Access Framework's open-document picker. Its result arrives in
//   onActivityResult, which NativeActivity doesn't pass on to native code.
// * The keyboard: NativeActivity's view isn't a text editor, so Android won't keep a keyboard up
//   for it; TextInput is one, and queues what is typed.
// * Leaving: eframe can't start twice in one process, so a destroyed activity ends the process.
package com.sepiidae.echobook;

import android.app.NativeActivity;
import android.content.Context;
import android.content.Intent;
import android.content.ClipData;
import android.database.Cursor;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.util.Log;
import android.view.View;
import android.view.WindowInsets;
import android.view.inputmethod.InputMethodManager;
import java.util.ArrayList;

public class EchoBookActivity extends NativeActivity {
    private static final String TAG = "EchoBook";
    private static final int PICK = 1;

    private static volatile EchoBookActivity current;
    /** Left, top, right, bottom (system bars and cutout) and the keyboard's height, in pixels. */
    private static volatile int[] insets = new int[5];
    private static volatile boolean haveInsets;
    /** True while the file picker is open. */
    private static volatile boolean picking;
    /** The picked files as {name, fd, name, fd, ...}; empty if cancelled; null when taken. */
    private static volatile String[] picked;

    private TextInput textInput;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        current = this;
        if ((getApplicationInfo().flags & android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0) {
            // Debug builds (build-apk.sh --debug): keep the screen on while the app is in front, so
            // on-device testing isn't interrupted by the screen timeout.
            getWindow().addFlags(android.view.WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        }
        // The keyboard's target (see TextInput): a 1x1 invisible view over the native one.
        textInput = new TextInput(this);
        addContentView(textInput, new android.view.ViewGroup.LayoutParams(1, 1));
        View decor = getWindow().getDecorView();
        decor.setOnApplyWindowInsetsListener((v, in) -> {
            readInsets(in);
            return v.onApplyWindowInsets(in);
        });
    }

    private static void readInsets(WindowInsets in) {
        int[] v = new int[5];
        if (Build.VERSION.SDK_INT >= 30) {
            android.graphics.Insets bars = in.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            v[0] = bars.left;
            v[1] = bars.top;
            v[2] = bars.right;
            v[3] = bars.bottom;
            v[4] = in.getInsets(WindowInsets.Type.ime()).bottom;
        } else {
            v[0] = in.getSystemWindowInsetLeft();
            v[1] = in.getSystemWindowInsetTop();
            v[2] = in.getSystemWindowInsetRight();
            v[3] = in.getSystemWindowInsetBottom();
        }
        insets = v;
        haveInsets = true;
    }

    /** Called from Rust: the current insets (see {@link #insets}). */
    public static int[] insets() {
        EchoBookActivity a = current;
        if (!haveInsets && a != null) {
            // The listener hasn't run yet: ask the window.
            WindowInsets in = a.getWindow().getDecorView().getRootWindowInsets();
            if (in != null) {
                readInsets(in);
            }
        }
        return insets.clone();
    }

    /** Called from Rust: open the system file picker. False if there is no activity. */
    public static boolean pickFiles() {
        final EchoBookActivity a = current;
        if (a == null) {
            return false;
        }
        picked = null;
        picking = true;
        a.runOnUiThread(() -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT);
            i.addCategory(Intent.CATEGORY_OPENABLE);
            // Every type: EPUBs and CBZs often come as application/octet-stream. The app says
            // which files it can't open.
            i.setType("*/*");
            i.putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true);
            try {
                a.startActivityForResult(i, PICK);
            } catch (Exception e) {
                Log.w(TAG, "no file picker", e);
                picked = new String[0];
                picking = false;
            }
        });
        return true;
    }

    /**
     * Called from Rust: the picked files once the picker has closed ({name, fd, ...}, empty if
     * cancelled), or null while it's still open. Rust owns the file descriptors and closes them.
     */
    public static String[] takePicked() {
        if (picking) {
            return null;
        }
        String[] r = picked;
        picked = null;
        return r == null ? new String[0] : r;
    }

    @Override
    protected void onActivityResult(int request, int result, Intent data) {
        super.onActivityResult(request, result, data);
        if (request != PICK) {
            return;
        }
        ArrayList<Uri> uris = new ArrayList<>();
        if (result == RESULT_OK && data != null) {
            ClipData clip = data.getClipData();
            if (clip != null) {
                for (int i = 0; i < clip.getItemCount(); i++) {
                    uris.add(clip.getItemAt(i).getUri());
                }
            } else if (data.getData() != null) {
                uris.add(data.getData());
            }
        }
        ArrayList<String> out = new ArrayList<>();
        for (Uri uri : uris) {
            try {
                ParcelFileDescriptor pfd = getContentResolver().openFileDescriptor(uri, "r");
                if (pfd == null) {
                    continue;
                }
                out.add(displayName(uri));
                out.add(Integer.toString(pfd.detachFd()));
            } catch (Exception e) {
                Log.w(TAG, "can't open a picked file", e);
            }
        }
        picked = out.toArray(new String[0]);
        picking = false;
    }

    private String displayName(Uri uri) {
        try (Cursor c = getContentResolver().query(uri, new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (c != null && c.moveToFirst() && !c.isNull(0)) {
                return c.getString(0);
            }
        } catch (Exception e) {
            Log.w(TAG, "no display name", e);
        }
        String last = uri.getLastPathSegment();
        return last != null ? last : "book";
    }

    /** Called from Rust: show or hide the on-screen keyboard for a text field. */
    public static void showKeyboard(final boolean show, final boolean password) {
        final EchoBookActivity a = current;
        if (a == null) {
            return;
        }
        a.runOnUiThread(() -> {
            InputMethodManager imm = (InputMethodManager) a.getSystemService(Context.INPUT_METHOD_SERVICE);
            TextInput v = a.textInput;
            if (show) {
                boolean changed = v.password != password;
                v.password = password;
                v.requestFocus();
                if (changed) {
                    imm.restartInput(v);
                }
                imm.showSoftInput(v, 0);
            } else {
                imm.hideSoftInputFromWindow(v.getWindowToken(), 0);
                v.clearFocus();
            }
        });
    }

    /** Called from Rust: the next thing the keyboard typed (see TextInput), or null. */
    public static String takeTextInput() {
        return TextInput.events.poll();
    }

    /** Called from Rust: dark status and navigation bar icons over a light app, light over dark. */
    public static void setLightBars(final boolean light) {
        final EchoBookActivity a = current;
        if (a == null || Build.VERSION.SDK_INT < 30) {
            return;
        }
        a.runOnUiThread(() -> {
            android.view.WindowInsetsController c = a.getWindow().getInsetsController();
            if (c != null) {
                int mask = android.view.WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                        | android.view.WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                c.setSystemBarsAppearance(light ? mask : 0, mask);
            }
        });
    }

    /**
     * Called from Rust: whether the active network is metered (mobile data, a metered hotspot).
     * With "Wi-Fi only" on, background downloads wait while it is. No network counts as metered.
     */
    public static boolean isMetered() {
        final EchoBookActivity a = current;
        if (a == null) {
            return false;
        }
        try {
            android.net.ConnectivityManager cm =
                (android.net.ConnectivityManager) a.getSystemService(Context.CONNECTIVITY_SERVICE);
            return cm == null || cm.isActiveNetworkMetered();
        } catch (RuntimeException e) {
            return false;
        }
    }

    /** Called from Rust: Back on the top screen leaves the app without closing it. */
    public static void moveToBack() {
        final EchoBookActivity a = current;
        if (a != null) {
            a.runOnUiThread(() -> a.moveTaskToBack(true));
        }
    }

    @Override
    protected void onDestroy() {
        // NativeActivity's onDestroy waits for android_main to return, which eframe never does, and
        // eframe can't be started again in this process. Saved state is already on disk (it is
        // written as it changes), so end the process; the next launch starts fresh.
        Log.i(TAG, "activity destroyed; exiting");
        current = null;
        stopService(new Intent(this, PlaybackService.class));
        android.os.Process.killProcess(android.os.Process.myPid());
    }
}
