package io.github.udeol.orgzr

import android.graphics.Color
import android.os.Bundle
import androidx.activity.OnBackPressedCallback
import androidx.activity.SystemBarStyle
import androidx.activity.enableEdgeToEdge
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat

class MainActivity : TauriActivity() {
  override fun onCreate(savedInstanceState: Bundle?) {
    // The page is dark whatever the system theme: light icons in the system bars.
    val bars = SystemBarStyle.dark(Color.TRANSPARENT)
    enableEdgeToEdge(bars, bars)
    super.onCreate(savedInstanceState)
    leaveWithoutQuitting()
    keepClearOfSystem()
  }

  // Reached only when the page does not listen for the back button. Quitting takes seconds,
  // and an app opened again meanwhile shows a black screen: step back, as Android 12 does.
  private fun leaveWithoutQuitting() {
    onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
      override fun handleOnBackPressed() {
        moveTaskToBack(true)
      }
    })
  }

  // Edge to edge, the page would run under the system bars and the keyboard, and what the web
  // view tells the page about them depends on its version: keep clear here, and tell it nothing.
  private fun keepClearOfSystem() {
    val covered = WindowInsetsCompat.Type.systemBars() or
      WindowInsetsCompat.Type.displayCutout() or
      WindowInsetsCompat.Type.ime()
    ViewCompat.setOnApplyWindowInsetsListener(findViewById(android.R.id.content)) { view, insets ->
      val room = insets.getInsets(covered)
      view.setPadding(room.left, room.top, room.right, room.bottom)
      WindowInsetsCompat.CONSUMED
    }
  }
}
