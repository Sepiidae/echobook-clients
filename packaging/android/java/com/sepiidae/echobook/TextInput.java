// The on-screen keyboard's way into egui. NativeActivity's own view isn't a text editor, so
// Android hides the keyboard again at once and gives it a dummy connection that drops what is
// typed. This invisible view is an editor: it takes focus while an egui text field wants input,
// and queues what the keyboard sends for Rust to turn into egui events (apps/mobile/src/ime.rs):
//
//   "p<text>"  composing text (the word being typed, underlined)
//   "c<text>"  committed text
//   "b<n>"     delete n characters before the cursor
//   "e"        the keyboard's Done / Enter
//
// Keys the keyboard sends as key events (backspace on an empty composition, say) reach Rust
// through NativeActivity's input queue as usual.
package com.sepiidae.echobook;

import android.content.Context;
import android.text.InputType;
import android.view.View;
import android.view.inputmethod.BaseInputConnection;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import java.util.concurrent.ConcurrentLinkedQueue;

final class TextInput extends View {
    static final ConcurrentLinkedQueue<String> events = new ConcurrentLinkedQueue<>();

    /** A password field: a keyboard that doesn't learn or suggest. */
    boolean password;

    TextInput(Context context) {
        super(context);
        setFocusable(true);
        setFocusableInTouchMode(true);
    }

    @Override
    public boolean onCheckIsTextEditor() {
        return true;
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo info) {
        info.inputType = InputType.TYPE_CLASS_TEXT | (password
                ? InputType.TYPE_TEXT_VARIATION_PASSWORD
                : InputType.TYPE_TEXT_VARIATION_URI);
        // No full-screen editor in landscape: the app's own field stays visible above the keyboard.
        info.imeOptions = EditorInfo.IME_ACTION_DONE | EditorInfo.IME_FLAG_NO_FULLSCREEN
                | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        if (password) {
            info.imeOptions |= EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING;
        }
        return new Connection(this);
    }

    private static final class Connection extends BaseInputConnection {
        private String composing = "";

        Connection(View view) {
            super(view, false);
        }

        @Override
        public boolean setComposingText(CharSequence text, int newCursorPosition) {
            composing = text.toString();
            events.add("p" + composing);
            return true;
        }

        @Override
        public boolean finishComposingText() {
            if (!composing.isEmpty()) {
                events.add("c" + composing);
                composing = "";
            }
            return true;
        }

        @Override
        public boolean commitText(CharSequence text, int newCursorPosition) {
            composing = "";
            events.add("c" + text);
            return true;
        }

        @Override
        public boolean deleteSurroundingText(int before, int after) {
            if (before > 0) {
                events.add("b" + before);
            }
            return true;
        }

        @Override
        public boolean performEditorAction(int action) {
            finishComposingText();
            events.add("e");
            return true;
        }
    }
}
