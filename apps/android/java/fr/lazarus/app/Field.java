package fr.lazarus.app;

import android.content.ClipDescription;
import android.content.Context;
import android.os.Bundle;
import android.text.Editable;
import android.text.InputType;
import android.text.TextWatcher;
import android.view.KeyEvent;
import android.view.inputmethod.EditorInfo;
import android.view.inputmethod.InputConnection;
import android.view.inputmethod.InputConnectionWrapper;
import android.view.inputmethod.InputContentInfo;
import android.view.inputmethod.InputMethodManager;
import android.widget.EditText;

/**
 * Invisible text field, a copy of the one the user sees. This is what the keyboard talks to: with a real
 * field, it offers its emojis, correction, dictation and gesture typing.
 */
final class Field extends EditText implements TextWatcher {
    // Same values as `keyboard::Purpose`.
    private static final int MESSAGE = 0, SECRET = 2, NUMBER = 3;

    private static final String[] IMAGES = {"image/gif", "image/webp", "image/png", "image/jpeg"};

    /** Number of the last text imposed by the app: it ignores what was typed before. */
    private int epoch;
    private int kind = -1;
    private boolean silent, planned;

    Field(Context c) {
        super(c);
        setAlpha(0);
        setBackground(null);
        setPadding(0, 0, 0, 0);
        setFocusableInTouchMode(true);
        addTextChangedListener(this);
        setOnEditorActionListener((v, action, e) -> {
            if (e == null || e.getAction() == KeyEvent.ACTION_DOWN) {
                tell();
                Fenetre.validate();
            }
            return true;
        });
    }

    @Override
    public void beforeTextChanged(CharSequence s, int beginning, int before, int after) {}

    @Override
    public void afterTextChanged(Editable e) {
        signal_call();
    }

    /** TextView already has one, but protected: the interface wants it public. */
    @Override
    public void onTextChanged(CharSequence s, int beginning, int before, int after) {}

    @Override
    protected void onSelectionChanged(int a, int b) {
        signal_call();
    }

    /** A key press changes the text, then the cursor: a single message, once both are done. */
    private void signal_call() {
        if (silent || planned || kind < 0) return;
        planned = true;
        post(this::tell);
    }

    private void tell() {
        planned = false;
        if (kind >= 0) Fenetre.typedText(epoch, getText().toString(), getSelectionStart(), getSelectionEnd());
    }

    void put_down(int epoch, String text, int a, int b, int kind, boolean show) {
        silent = true;
        try {
            if (kind != this.kind) {
                this.kind = kind;
                set_setting(kind);
            }
            if (!getText().toString().equals(text)) setText(text);
            int n = length();
            setSelection(Math.min(a, n), Math.min(b, n));
        } finally {
            silent = false;
        }
        this.epoch = epoch;
        if (show) show();
    }

    private void set_setting(int kind) {
        int withoutFullScreen = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        if (kind == MESSAGE) {
            setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_SHORT_MESSAGE | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                    | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
            setImeOptions(EditorInfo.IME_FLAG_NO_ENTER_ACTION | withoutFullScreen);
            return;
        }
        // A secret (password, code): the keyboard must neither learn it nor suggest it elsewhere.
        setInputType(kind == NUMBER ? InputType.TYPE_CLASS_PHONE
                : kind == SECRET ? InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD
                : InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        setImeOptions(EditorInfo.IME_ACTION_DONE | withoutFullScreen | (kind == SECRET ? EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING : 0));
    }

    private InputMethodManager keyboard() {
        return getContext().getSystemService(InputMethodManager.class);
    }

    void show() {
        requestFocus();
        keyboard().showSoftInput(this, 0);
    }

    void hide() {
        kind = -1;
        keyboard().hideSoftInputFromWindow(getWindowToken(), 0);
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo i) {
        InputConnection c = super.onCreateInputConnection(i);
        if (c == null) return null;
        // Opens the keyboard's GIFs and stickers where an image makes sense.
        i.contentMimeTypes = kind == MESSAGE ? IMAGES : null;
        return new LinkUp(c, this);
    }

    private static final class LinkUp extends InputConnectionWrapper {
        private final Field field;

        LinkUp(InputConnection c, Field field) {
            super(c, true);
            this.field = field;
        }

        /** GIF, sticker or image picked in the keyboard. */
        @Override
        public boolean commitContent(InputContentInfo c, int flags, Bundle options) {
            if (field.kind != MESSAGE || !accepted(c.getDescription())) return false;
            if ((flags & INPUT_CONTENT_GRANT_READ_URI_PERMISSION) != 0) {
                try {
                    c.requestPermission();
                } catch (RuntimeException e) {
                    return false;
                }
            }
            ((Fenetre) field.getContext()).receive(c.getContentUri(), c::releasePermission);
            return true;
        }

        private static boolean accepted(ClipDescription d) {
            for (String t : IMAGES) if (d.hasMimeType(t)) return true;
            return false;
        }

        /** Otherwise the key press would go to the native window, and be counted twice. */
        @Override
        public boolean sendKeyEvent(KeyEvent e) {
            return e.getAction() == KeyEvent.ACTION_DOWN ? field.onKeyDown(e.getKeyCode(), e) : field.onKeyUp(e.getKeyCode(), e);
        }
    }
}
