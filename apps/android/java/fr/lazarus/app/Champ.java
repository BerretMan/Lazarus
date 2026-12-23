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
 * Champ de texte invisible, copie de celui que l'utilisateur voit. C'est à lui que parle le clavier : avec un vrai champ,
 * il propose ses emojis, la correction, la dictée et le glissement.
 */
final class Champ extends EditText implements TextWatcher {
    // Mêmes valeurs que `clavier::Genre`.
    private static final int MESSAGE = 0, SECRET = 2, NUMERO = 3;

    private static final String[] IMAGES = {"image/gif", "image/webp", "image/png", "image/jpeg"};

    /** Numéro du dernier texte imposé par l'appli : elle ignore ce qui a été tapé avant. */
    private int epoque;
    private int genre = -1;
    private boolean muet, prevu;

    Champ(Context c) {
        super(c);
        setAlpha(0);
        setBackground(null);
        setPadding(0, 0, 0, 0);
        setFocusableInTouchMode(true);
        addTextChangedListener(this);
        setOnEditorActionListener((v, action, e) -> {
            if (e == null || e.getAction() == KeyEvent.ACTION_DOWN) {
                dire();
                Fenetre.valider();
            }
            return true;
        });
    }

    @Override
    public void beforeTextChanged(CharSequence s, int debut, int avant, int apres) {}

    @Override
    public void afterTextChanged(Editable e) {
        signaler();
    }

    /** TextView en a déjà une, protégée : l'interface la veut publique. */
    @Override
    public void onTextChanged(CharSequence s, int debut, int avant, int apres) {}

    @Override
    protected void onSelectionChanged(int a, int b) {
        signaler();
    }

    /** Une frappe change le texte puis le curseur : un seul envoi, une fois les deux faits. */
    private void signaler() {
        if (muet || prevu || genre < 0) return;
        prevu = true;
        post(this::dire);
    }

    private void dire() {
        prevu = false;
        if (genre >= 0) Fenetre.saisi(epoque, getText().toString(), getSelectionStart(), getSelectionEnd());
    }

    void poser(int epoque, String texte, int a, int b, int genre, boolean montrer) {
        muet = true;
        try {
            if (genre != this.genre) {
                this.genre = genre;
                regler(genre);
            }
            if (!getText().toString().equals(texte)) setText(texte);
            int n = length();
            setSelection(Math.min(a, n), Math.min(b, n));
        } finally {
            muet = false;
        }
        this.epoque = epoque;
        if (montrer) montrer();
    }

    private void regler(int genre) {
        int sansPleinEcran = EditorInfo.IME_FLAG_NO_FULLSCREEN | EditorInfo.IME_FLAG_NO_EXTRACT_UI;
        if (genre == MESSAGE) {
            setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_SHORT_MESSAGE | InputType.TYPE_TEXT_FLAG_CAP_SENTENCES
                    | InputType.TYPE_TEXT_FLAG_AUTO_CORRECT | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
            setImeOptions(EditorInfo.IME_FLAG_NO_ENTER_ACTION | sansPleinEcran);
            return;
        }
        // Un secret (mot de passe, code) : le clavier ne doit ni l'apprendre ni le proposer ailleurs.
        setInputType(genre == NUMERO ? InputType.TYPE_CLASS_PHONE
                : genre == SECRET ? InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_PASSWORD
                : InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS);
        setImeOptions(EditorInfo.IME_ACTION_DONE | sansPleinEcran | (genre == SECRET ? EditorInfo.IME_FLAG_NO_PERSONALIZED_LEARNING : 0));
    }

    private InputMethodManager clavier() {
        return getContext().getSystemService(InputMethodManager.class);
    }

    void montrer() {
        requestFocus();
        clavier().showSoftInput(this, 0);
    }

    void cacher() {
        genre = -1;
        clavier().hideSoftInputFromWindow(getWindowToken(), 0);
    }

    @Override
    public InputConnection onCreateInputConnection(EditorInfo i) {
        InputConnection c = super.onCreateInputConnection(i);
        if (c == null) return null;
        // Ouvre les GIF et les autocollants du clavier, là où une image a un sens.
        i.contentMimeTypes = genre == MESSAGE ? IMAGES : null;
        return new Liaison(c, this);
    }

    private static final class Liaison extends InputConnectionWrapper {
        private final Champ champ;

        Liaison(InputConnection c, Champ champ) {
            super(c, true);
            this.champ = champ;
        }

        /** GIF, autocollant ou image choisi dans le clavier. */
        @Override
        public boolean commitContent(InputContentInfo c, int drapeaux, Bundle options) {
            if (champ.genre != MESSAGE || !accepte(c.getDescription())) return false;
            if ((drapeaux & INPUT_CONTENT_GRANT_READ_URI_PERMISSION) != 0) {
                try {
                    c.requestPermission();
                } catch (RuntimeException e) {
                    return false;
                }
            }
            ((Fenetre) champ.getContext()).recevoir(c.getContentUri(), c::releasePermission);
            return true;
        }

        private static boolean accepte(ClipDescription d) {
            for (String t : IMAGES) if (d.hasMimeType(t)) return true;
            return false;
        }

        /** Sinon la touche irait à la fenêtre native, et serait comptée deux fois. */
        @Override
        public boolean sendKeyEvent(KeyEvent e) {
            return e.getAction() == KeyEvent.ACTION_DOWN ? champ.onKeyDown(e.getKeyCode(), e) : champ.onKeyUp(e.getKeyCode(), e);
        }
    }
}
