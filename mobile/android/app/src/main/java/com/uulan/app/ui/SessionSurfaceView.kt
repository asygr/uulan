package com.uulan.app.ui

import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.os.Build
import android.os.SystemClock
import android.text.InputType
import android.view.HapticFeedbackConstants
import android.view.InputDevice
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.PointerIcon
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewConfiguration
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import com.uulan.app.core.RemoteCursor
import com.uulan.app.core.SessionEngine
import com.uulan.app.core.UulanNative
import com.uulan.app.input.Keys
import com.uulan.app.input.PictureLayout
import com.uulan.app.input.TouchGestureStateMachine
import com.uulan.app.media.Renderer
import com.uulan.app.media.VideoDecoder
import com.uulan.app.model.TouchMode
import kotlin.math.max
import kotlin.math.roundToInt

/**
 * Combines hardware-decoded [SurfaceView] rendering ([Renderer]), local zero-latency remote cursor overlay,
 * dual-mode touch gesture state machine ([TouchGestureStateMachine]), external mouse/touchpad/keyboard capture,
 * and soft-keyboard IME bridge.
 */
class SessionSurfaceView(
    context: Context,
    private val engine: SessionEngine,
) : FrameLayout(context) {
    private val surfaceView = SurfaceView(context)
    private val overlay = CursorOverlay(context)
    private val layout = PictureLayout()
    private val density = resources.displayMetrics.density

    private var boundDecoder: VideoDecoder? = null
    private var renderer: Renderer? = null
    private var remoteCursor = RemoteCursor(0, 0, 0, null)
    private var hostIsMac = true
    private var swapCtrlCmd = true
    private var cursorInVideo = false
    private var hapticEnabled = true
    private var gameMode = false
    private var mouseInUse = false
    private var virtualMouseOpen = false
    private var frameRate = 120
    private var softKeyboard = false

    private val heldKeys = LinkedHashSet<Int>()
    private var winForMeta = false
    private var metaDown = false
    private var mouseButtonsDown = 0
    private var pressHere = false
    private var secondaryAt = 0L
    private var scrollRestV = 0f
    private var scrollRestH = 0f

    var onKeyboardHiddenByHardware: () -> Unit = {}

    private val sink = object : TouchGestureStateMachine.InputSink {
        override fun movePointer(xNorm: Float, yNorm: Float) {
            engine.sendMouseMove(
                PictureLayout.normalizedToU16(xNorm),
                PictureLayout.normalizedToU16(yNorm),
            )
            followPointer()
            overlay.invalidate()
        }

        override fun moveRelative(dx: Int, dy: Int) {
            engine.sendMouseRelative(dx, dy)
        }

        override fun mouseButton(button: Int, down: Boolean, xNorm: Float, yNorm: Float, here: Boolean) {
            engine.sendMouseButton(
                button,
                down,
                PictureLayout.normalizedToU16(xNorm),
                PictureLayout.normalizedToU16(yNorm),
                here,
            )
        }

        override fun scroll(dx: Int, dy: Int) {
            engine.sendScroll(dx, dy, precise = true)
        }

        override fun onLayoutChanged() {
            layoutPicture()
        }

        override fun onHaptic() {
            if (hapticEnabled) performHapticFeedback(HapticFeedbackConstants.LONG_PRESS)
        }
    }

    private val gesture = TouchGestureStateMachine(
        layout = layout,
        density = density,
        touchSlop = ViewConfiguration.get(context).scaledTouchSlop.toFloat(),
        sink = sink,
    )

    private val longPressRunnable = Runnable { gesture.onLongPress() }

    init {
        setBackgroundColor(Color.BLACK)
        addView(surfaceView, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        addView(overlay, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
        isFocusable = true
        isFocusableInTouchMode = true

        surfaceView.holder.addCallback(object : SurfaceHolder.Callback2 {
            override fun surfaceCreated(holder: SurfaceHolder) {}

            override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
                renderer?.setWindow(holder.surface, width, height)
                applyFrameRateHint(holder.surface)
            }

            override fun surfaceRedrawNeeded(holder: SurfaceHolder) {
                renderer?.redrawAndWait()
            }

            override fun surfaceRedrawNeededAsync(holder: SurfaceHolder, drawingFinished: Runnable) {
                renderer?.redraw(drawingFinished) ?: drawingFinished.run()
            }

            override fun surfaceDestroyed(holder: SurfaceHolder) {
                renderer?.dropWindow()
            }
        })
    }

    fun attachDecoder(decoder: VideoDecoder?) {
        if (boundDecoder === decoder) return
        renderer?.stop()
        renderer = null
        boundDecoder = decoder
        if (decoder != null) {
            val newRenderer = Renderer(decoder.texture) {
                post {
                    renderer?.stop()
                    renderer = null
                    boundDecoder = null
                    attachDecoder(engine.videoDecoder)
                }
            }
            renderer = newRenderer
            newRenderer.place(layout.placement())
            val holder = surfaceView.holder
            if (holder.surface?.isValid == true) {
                val frame = holder.surfaceFrame
                newRenderer.setWindow(holder.surface, frame.width(), frame.height())
            }
        }
    }

    fun updateSessionProps(
        pictureWidth: Int,
        pictureHeight: Int,
        fps: Int,
        touchMode: TouchMode,
        sensitivity: Float,
        naturalScroll: Boolean,
        haptic: Boolean,
        gameMode: Boolean,
        virtualMouseOpen: Boolean = false,
        cursorInVideo: Boolean,
        hostIsMac: Boolean,
        swapCtrlCmd: Boolean,
        coveredBottomPx: Int,
        coveredRightPx: Int = 0,
    ) {
        if (pictureWidth > 0 && pictureHeight > 0 &&
            (layout.pictureWidth != pictureWidth || layout.pictureHeight != pictureHeight)
        ) {
            layout.pictureWidth = pictureWidth
            layout.pictureHeight = pictureHeight
            layoutPicture()
        }
        if (frameRate != fps && fps > 0) {
            frameRate = fps
            applyFrameRateHint(surfaceView.holder.surface)
        }
        gesture.mode = touchMode
        gesture.sensitivity = sensitivity
        gesture.naturalScroll = naturalScroll
        gesture.relativeMode = gameMode
        this.hapticEnabled = haptic
        this.virtualMouseOpen = virtualMouseOpen
        this.cursorInVideo = cursorInVideo
        this.hostIsMac = hostIsMac
        this.swapCtrlCmd = swapCtrlCmd
        if (this.gameMode != gameMode) {
            this.gameMode = gameMode
            updatePointerCapture()
        }
        var layoutDirty = false
        if (layout.coveredBottom != coveredBottomPx.toFloat()) {
            val growing = coveredBottomPx > layout.coveredBottom
            layout.coveredBottom = coveredBottomPx.toFloat()
            if (growing) layout.bringIntoSight(gesture.pointerY, 48f * density)
            layoutDirty = true
        }
        if (layout.coveredRight != coveredRightPx.toFloat()) {
            layout.coveredRight = coveredRightPx.toFloat()
            layoutDirty = true
        }
        if (layoutDirty) layoutPicture()
        overlay.invalidate()
    }

    fun updateRemoteCursor(cursor: RemoteCursor) {
        remoteCursor = cursor
        overlay.invalidate()
    }

    fun nudgeFromVirtualMouse(dxPx: Float, dyPx: Float, dtMs: Long) {
        gesture.nudgeRelativeOrPointer(dxPx, dyPx, dtMs)
    }

    fun buttonFromVirtualMouse(button: Int, down: Boolean) {
        sink.mouseButton(button, down, gesture.pointerX, gesture.pointerY, gameMode)
    }

    fun wheelFromVirtualMouse(dy: Int) {
        sink.scroll(0, dy)
    }

    fun resetZoom() {
        layout.zoom = 1f
        layout.panX = 0f
        layout.panY = 0f
        layoutPicture()
    }

    fun showSoftKeyboard(show: Boolean) {
        val imm = context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        softKeyboard = show
        if (show) {
            requestFocus()
            imm.restartInput(this)
            imm.showSoftInput(this, 0)
        } else {
            imm.hideSoftInputFromWindow(windowToken, 0)
            imm.restartInput(this)
        }
    }

    private fun applyFrameRateHint(target: Surface?) {
        if (Build.VERSION.SDK_INT < 30 || target == null || !target.isValid) return
        runCatching {
            target.setFrameRate(frameRate.toFloat(), Surface.FRAME_RATE_COMPATIBILITY_FIXED_SOURCE)
        }
    }

    private fun layoutPicture() {
        if (width <= 0 || height <= 0) return
        layout.clampPan()
        renderer?.place(layout.placement())
        overlay.invalidate()
    }

    private fun followPointer() {
        if (!layout.movable()) return
        val s = layout.shown()
        val px = s.left + gesture.pointerX * s.width
        val py = s.top + gesture.pointerY * s.height
        val margin = 40f * density
        val bottom = height - layout.coveredBottom - margin
        var changed = false
        if (px < margin) { layout.panX += margin - px; changed = true }
        if (px > width - margin) { layout.panX -= px - (width - margin); changed = true }
        if (py < margin) { layout.panY += margin - py; changed = true }
        if (py > bottom) { layout.panY -= py - bottom; changed = true }
        if (changed) layoutPicture()
    }

    override fun onAttachedToWindow() {
        super.onAttachedToWindow()
        post { if (!hasFocus()) requestFocus() }
        if (Build.VERSION.SDK_INT >= 30) {
            requestUnbufferedDispatch(InputDevice.SOURCE_CLASS_POINTER or InputDevice.SOURCE_CLASS_TRACKBALL)
        }
    }

    override fun onDetachedFromWindow() {
        removeCallbacks(longPressRunnable)
        releaseHeldInputs()
        renderer?.stop()
        renderer = null
        boundDecoder = null
        super.onDetachedFromWindow()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        layout.viewWidth = w
        layout.viewHeight = h
        layoutPicture()
        engine.updateViewport(w, h)
    }

    override fun onWindowFocusChanged(hasWindowFocus: Boolean) {
        super.onWindowFocusChanged(hasWindowFocus)
        if (hasWindowFocus) {
            updatePointerCapture()
        } else {
            releaseHeldInputs()
        }
    }

    private fun releaseHeldInputs() {
        for (code in heldKeys.toList()) engine.sendKey(code, false)
        heldKeys.clear()
        winForMeta = false
        metaDown = false
        if (mouseButtonsDown != 0) {
            for ((bit, btn) in BUTTON_MAP) {
                if (mouseButtonsDown and bit != 0) {
                    sink.mouseButton(btn, false, gesture.pointerX, gesture.pointerY, gameMode)
                }
            }
            mouseButtonsDown = 0
        }
        engine.releaseAllInput()
    }

    // ---- Touch & external mouse handling ----

    override fun onTouchEvent(event: MotionEvent): Boolean {
        if (fromMouse(event)) return handleMouseTouch(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_DOWN -> {
                requestFocus()
                gesture.onDown(event.x, event.y, event.eventTime)
                postDelayed(longPressRunnable, TouchGestureStateMachine.LONG_PRESS_MS)
            }
            MotionEvent.ACTION_POINTER_DOWN -> {
                removeCallbacks(longPressRunnable)
                if (event.pointerCount >= 2) {
                    gesture.onPointerDown(
                        event.pointerCount,
                        event.getX(0),
                        event.getY(0),
                        event.getX(1),
                        event.getY(1),
                        event.eventTime,
                    )
                }
            }
            MotionEvent.ACTION_MOVE -> {
                if (event.pointerCount >= 2) {
                    removeCallbacks(longPressRunnable)
                    gesture.onTwoFingerMove(
                        event.getX(0),
                        event.getY(0),
                        event.getX(1),
                        event.getY(1),
                        event.eventTime,
                    )
                } else {
                    // A finger that moved past the slop before the long press fired keeps moving
                    // the pointer: onLongPress ignores it.
                    gesture.onSingleMove(event.x, event.y, event.eventTime)
                }
            }
            MotionEvent.ACTION_POINTER_UP -> {
                val stays = if (event.actionIndex == 0) 1 else 0
                if (stays < event.pointerCount) {
                    gesture.onPointerUp(
                        event.pointerCount - 1,
                        event.getX(stays),
                        event.getY(stays),
                        event.eventTime,
                    )
                }
            }
            MotionEvent.ACTION_UP, MotionEvent.ACTION_CANCEL -> {
                removeCallbacks(longPressRunnable)
                gesture.onUp(
                    event.x,
                    event.y,
                    event.eventTime,
                    event.actionMasked == MotionEvent.ACTION_CANCEL,
                )
            }
        }
        return true
    }

    private fun fromMouse(event: MotionEvent): Boolean =
        event.isFromSource(InputDevice.SOURCE_MOUSE) || event.getToolType(0) == MotionEvent.TOOL_TYPE_MOUSE

    private fun handleMouseTouch(event: MotionEvent): Boolean {
        requestFocus()
        if (event.actionMasked == MotionEvent.ACTION_DOWN) pressHere = true
        mouseAt(event.x, event.y)
        updateMouseButtons(event.buttonState)
        if (event.actionMasked == MotionEvent.ACTION_UP || event.actionMasked == MotionEvent.ACTION_CANCEL) {
            pressHere = false
        }
        return true
    }

    override fun onGenericMotionEvent(event: MotionEvent): Boolean {
        if (!event.isFromSource(InputDevice.SOURCE_CLASS_POINTER)) return super.onGenericMotionEvent(event)
        val mouse = fromMouse(event)
        when (event.actionMasked) {
            MotionEvent.ACTION_HOVER_MOVE, MotionEvent.ACTION_HOVER_ENTER -> {
                if (!mouse) return super.onGenericMotionEvent(event)
                mouseAt(event.x, event.y)
                updateMouseButtons(if (pressHere) event.buttonState else event.buttonState and mouseButtonsDown)
            }
            MotionEvent.ACTION_SCROLL -> {
                scrollRestV += event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f
                scrollRestH += event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f
                val v = scrollRestV.roundToInt()
                val h = scrollRestH.roundToInt()
                if (v != 0 || h != 0) {
                    scrollRestV -= v
                    scrollRestH -= h
                    engine.sendScroll(h, v, preciseScroll(event))
                }
            }
            MotionEvent.ACTION_BUTTON_PRESS, MotionEvent.ACTION_BUTTON_RELEASE -> {
                if (!mouse) return super.onGenericMotionEvent(event)
                if (pressHere) mouseAt(event.x, event.y)
                if (event.buttonState and MotionEvent.BUTTON_SECONDARY != 0) {
                    secondaryAt = SystemClock.uptimeMillis()
                }
                updateMouseButtons(if (pressHere) event.buttonState else event.buttonState and mouseButtonsDown)
            }
            else -> return super.onGenericMotionEvent(event)
        }
        return true
    }

    override fun onCapturedPointerEvent(event: MotionEvent): Boolean {
        when (event.actionMasked) {
            MotionEvent.ACTION_MOVE, MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP -> {
                if (event.x != 0f || event.y != 0f) {
                    if (gameMode) {
                        engine.sendMouseRelative(
                            (event.x * gesture.sensitivity).roundToInt(),
                            (event.y * gesture.sensitivity).roundToInt(),
                        )
                    } else {
                        val s = layout.shown()
                        if (s.width > 0f && s.height > 0f) {
                            gesture.pointerX = (gesture.pointerX + event.x / s.width).coerceIn(0f, 1f)
                            gesture.pointerY = (gesture.pointerY + event.y / s.height).coerceIn(0f, 1f)
                            sink.movePointer(gesture.pointerX, gesture.pointerY)
                        }
                    }
                }
            }
            MotionEvent.ACTION_SCROLL -> {
                val v = (event.getAxisValue(MotionEvent.AXIS_VSCROLL) * 120f).roundToInt()
                val h = (event.getAxisValue(MotionEvent.AXIS_HSCROLL) * 120f).roundToInt()
                if (v != 0 || h != 0) engine.sendScroll(h, v, preciseScroll(event))
            }
        }
        updateMouseButtons(event.buttonState)
        return true
    }

    /** A mouse wheel moves whole notches; a touchpad scrolls in fractions of one. */
    private fun preciseScroll(event: MotionEvent): Boolean =
        event.getAxisValue(MotionEvent.AXIS_VSCROLL) % 1f != 0f || event.getAxisValue(MotionEvent.AXIS_HSCROLL) % 1f != 0f

    private fun mouseAt(x: Float, y: Float) {
        if (!mouseInUse) {
            mouseInUse = true
            updatePointerCapture()
        }
        val (rx, ry) = layout.toRemote(x, y)
        gesture.pointerX = rx
        gesture.pointerY = ry
        if (!gameMode) sink.movePointer(rx, ry)
        overlay.invalidate()
    }

    private fun updateMouseButtons(state: Int) {
        val wanted = state and MOUSE_BUTTON_MASK
        val changed = wanted xor mouseButtonsDown
        if (changed == 0) return
        for ((bit, btn) in BUTTON_MAP) {
            if (changed and bit == 0) continue
            val down = wanted and bit != 0
            if (down && bit == MotionEvent.BUTTON_SECONDARY) secondaryAt = SystemClock.uptimeMillis()
            sink.mouseButton(btn, down, gesture.pointerX, gesture.pointerY, gameMode)
        }
        mouseButtonsDown = wanted
    }

    override fun onResolvePointerIcon(event: MotionEvent, pointerIndex: Int): PointerIcon =
        PointerIcon.getSystemIcon(context, PointerIcon.TYPE_NULL)

    private fun updatePointerCapture() {
        val want = mouseInUse && gameMode
        if (want && hasWindowFocus() && !hasPointerCapture()) {
            requestPointerCapture()
        } else if (!want && hasPointerCapture()) {
            releasePointerCapture()
        }
    }

    // ---- Soft keyboard IME & Physical keyboard ----

    override fun onCheckIsTextEditor(): Boolean = softKeyboard

    override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
        if (!softKeyboard) return null
        outAttrs.inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
        outAttrs.imeOptions = EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_FLAG_NO_EXTRACT_UI or
            EditorInfo.IME_ACTION_NONE
        outAttrs.initialSelStart = 0
        outAttrs.initialSelEnd = 0
        return object : BaseInputConnection(this, true) {
            private fun clear() {
                val text = editable ?: return
                removeComposingSpans(text)
                text.clear()
            }

            override fun commitText(text: CharSequence, newCursorPosition: Int): Boolean {
                clear()
                sendCommittedText(text.toString())
                return true
            }

            override fun finishComposingText(): Boolean {
                val text = editable
                val composed = if (text != null) {
                    val start = getComposingSpanStart(text)
                    val end = getComposingSpanEnd(text)
                    if (start in 0 until end) text.subSequence(start, end).toString() else ""
                } else {
                    ""
                }
                clear()
                if (composed.isNotEmpty()) sendCommittedText(composed)
                return true
            }

            override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
                val text = editable
                if (text != null && text.isNotEmpty()) return super.deleteSurroundingText(beforeLength, afterLength)
                repeat(max(1, beforeLength)) {
                    engine.sendKey(Keys.BACKSPACE, true)
                    engine.sendKey(Keys.BACKSPACE, false)
                }
                repeat(afterLength) {
                    engine.sendKey(Keys.DELETE, true)
                    engine.sendKey(Keys.DELETE, false)
                }
                return true
            }

            override fun sendKeyEvent(event: KeyEvent): Boolean {
                handleSoftKey(event)
                return true
            }

            override fun performEditorAction(actionCode: Int): Boolean {
                engine.sendKey(Keys.ENTER, true)
                engine.sendKey(Keys.ENTER, false)
                return true
            }
        }
    }

    private fun sendCommittedText(text: String) {
        val lines = text.split('\n')
        lines.forEachIndexed { i, line ->
            if (line.isNotEmpty()) engine.sendText(line)
            if (i < lines.size - 1) {
                engine.sendKey(Keys.ENTER, true)
                engine.sendKey(Keys.ENTER, false)
            }
        }
    }

    override fun dispatchKeyEventPreIme(event: KeyEvent): Boolean =
        handlePhysicalKey(event) || super.dispatchKeyEventPreIme(event)

    override fun onKeyDown(keyCode: Int, event: KeyEvent): Boolean =
        handlePhysicalKey(event) || handleSoftKey(event) || super.onKeyDown(keyCode, event)

    override fun onKeyUp(keyCode: Int, event: KeyEvent): Boolean =
        handlePhysicalKey(event) || handleSoftKey(event) || super.onKeyUp(keyCode, event)

    private fun handlePhysicalKey(event: KeyEvent): Boolean {
        val code = event.keyCode
        if ((code == KeyEvent.KEYCODE_BACK || code == KeyEvent.KEYCODE_FORWARD) &&
            event.isFromSource(InputDevice.SOURCE_MOUSE)
        ) {
            val bit = if (code == KeyEvent.KEYCODE_BACK) MotionEvent.BUTTON_BACK else MotionEvent.BUTTON_FORWARD
            val down = event.action == KeyEvent.ACTION_DOWN
            if (code == KeyEvent.KEYCODE_BACK && down &&
                (mouseButtonsDown and MotionEvent.BUTTON_SECONDARY != 0 ||
                    SystemClock.uptimeMillis() - secondaryAt < RIGHT_AS_BACK_MS)
            ) {
                return true
            }
            if (down && event.repeatCount == 0) updateMouseButtons(mouseButtonsDown or bit)
            else if (!down) updateMouseButtons(mouseButtonsDown and bit.inv())
            return true
        }
        val device = event.device ?: return false
        if (device.isVirtual || !event.isFromSource(InputDevice.SOURCE_KEYBOARD) ||
            device.keyboardType != InputDevice.KEYBOARD_TYPE_ALPHABETIC
        ) {
            return false
        }
        if (event.action == KeyEvent.ACTION_MULTIPLE) return false
        val rawScancode = Keys.forPhysicalKeyCode(code) ?: return false
        val scancode = mapPhysicalScancode(rawScancode)
        val down = event.action == KeyEvent.ACTION_DOWN
        if (softKeyboard && down) {
            showSoftKeyboard(false)
            onKeyboardHiddenByHardware()
        }

        val isMeta = code == KeyEvent.KEYCODE_META_LEFT || code == KeyEvent.KEYCODE_META_RIGHT
        if (isMeta) {
            metaDown = down
        } else if (!metaDown) {
            val metaHeld = event.metaState and KeyEvent.META_META_ON != 0
            val mappedMeta = mapPhysicalScancode(Keys.WIN)
            if (metaHeld && down && !winForMeta) {
                sendTrackKey(mappedMeta, true)
                winForMeta = true
            } else if (!metaHeld && winForMeta) {
                sendTrackKey(mappedMeta, false)
                winForMeta = false
            }
        }
        sendTrackKey(scancode, down)
        if (!down && winForMeta && !KeyEvent.isModifierKey(code)) {
            sendTrackKey(mapPhysicalScancode(Keys.WIN), false)
            winForMeta = false
        }
        return true
    }

    private fun mapPhysicalScancode(scancode: Int): Int {
        if (!hostIsMac || !swapCtrlCmd) return scancode
        return when (scancode) {
            Keys.CTRL -> Keys.WIN
            Keys.CTRL_RIGHT -> Keys.WIN_RIGHT
            Keys.WIN -> Keys.CTRL
            Keys.WIN_RIGHT -> Keys.CTRL_RIGHT
            else -> scancode
        }
    }

    private fun sendTrackKey(scancode: Int, down: Boolean) {
        if (down) heldKeys.add(scancode) else heldKeys.remove(scancode)
        engine.sendKey(scancode, down)
    }

    private fun handleSoftKey(event: KeyEvent): Boolean {
        val code = Keys.forPhysicalKeyCode(event.keyCode)
        val down = event.action == KeyEvent.ACTION_DOWN
        if (code != null && !KeyEvent.isModifierKey(event.keyCode) && event.keyCode !in KeyEvent.KEYCODE_A..KeyEvent.KEYCODE_Z &&
            event.keyCode !in KeyEvent.KEYCODE_0..KeyEvent.KEYCODE_9
        ) {
            engine.sendKey(code, down)
            return true
        }
        if (down && event.unicodeChar != 0) {
            sendCommittedText(String(Character.toChars(event.unicodeChar)))
            return true
        }
        return !down && event.unicodeChar != 0
    }

    private inner class CursorOverlay(context: Context) : View(context) {
        private val fill = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.WHITE }
        private val edge = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = Color.BLACK
            style = Paint.Style.STROKE
            strokeWidth = 1.0f * density
        }
        private val bitmapPaint = Paint(Paint.FILTER_BITMAP_FLAG)
        private val arrow = Path()
        private val src = Rect()
        private val dst = RectF()

        init {
            setWillNotDraw(false)
        }

        override fun onDraw(canvas: Canvas) {
            if (cursorInVideo || gameMode) return
            if (gesture.mode != TouchMode.Trackpad && !mouseInUse && !virtualMouseOpen) return
            val s = layout.shown()
            if (s.width <= 0f || s.height <= 0f) return
            val px = s.left + gesture.pointerX * s.width
            val py = s.top + gesture.pointerY * s.height
            val bmp = remoteCursor.bitmap
            if (bmp != null && !bmp.isRecycled) {
                val maxSide = max(bmp.width, bmp.height).coerceAtLeast(1).toFloat()
                val naturalScale = if (layout.pictureWidth > 0) {
                    s.width / layout.pictureWidth.toFloat()
                } else {
                    0.32f * density
                }
                val scale = naturalScale.coerceIn((14f * density) / maxSide, (22f * density) / maxSide)
                src.set(0, 0, bmp.width, bmp.height)
                dst.set(
                    px - remoteCursor.hotX * scale,
                    py - remoteCursor.hotY * scale,
                    px + (bmp.width - remoteCursor.hotX) * scale,
                    py + (bmp.height - remoteCursor.hotY) * scale,
                )
                canvas.drawBitmap(bmp, src, dst, bitmapPaint)
                return
            }
            arrow.reset()
            arrow.moveTo(px, py)
            arrow.lineTo(px, py + 14f * density)
            arrow.lineTo(px + 3.5f * density, py + 11f * density)
            arrow.lineTo(px + 6.2f * density, py + 16.5f * density)
            arrow.lineTo(px + 8.2f * density, py + 15.6f * density)
            arrow.lineTo(px + 5.6f * density, py + 10.2f * density)
            arrow.lineTo(px + 10.2f * density, py + 10.2f * density)
            arrow.close()
            canvas.drawPath(arrow, fill)
            canvas.drawPath(arrow, edge)
        }
    }

    companion object {
        private const val RIGHT_AS_BACK_MS = 300L

        private val BUTTON_MAP = listOf(
            MotionEvent.BUTTON_PRIMARY to UulanNative.BUTTON_LEFT,
            MotionEvent.BUTTON_SECONDARY to UulanNative.BUTTON_RIGHT,
            MotionEvent.BUTTON_TERTIARY to UulanNative.BUTTON_MIDDLE,
            MotionEvent.BUTTON_BACK to UulanNative.BUTTON_X1,
            MotionEvent.BUTTON_FORWARD to UulanNative.BUTTON_X2,
        )
        private val MOUSE_BUTTON_MASK = BUTTON_MAP.fold(0) { acc, (bit, _) -> acc or bit }
    }
}
