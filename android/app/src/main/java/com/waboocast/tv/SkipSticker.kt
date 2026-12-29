package com.waboocast.tv

import android.animation.ValueAnimator
import android.content.Context
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Typeface
import android.util.AttributeSet
import android.view.View
import android.view.animation.LinearInterpolator
import kotlin.math.sin

/** Small, non-interactive confirmation drawn above the player surface. */
class SkipSticker(context: Context, attrs: AttributeSet) : View(context, attrs) {
    private val mascot = checkNotNull(context.getDrawable(R.drawable.waboo_inverted)).apply {
        setBounds(9, 20, 77, 83)
    }
    private val ink = context.getColor(R.color.ink)
    private val indigo = context.getColor(R.color.blue)
    private val mint = 0xffa9ffdb.toInt()
    private val paint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
        strokeJoin = Paint.Join.ROUND
        strokeCap = Paint.Cap.ROUND
        typeface = Typeface.create("sans-serif-black", Typeface.BOLD_ITALIC)
        textSize = 31f
        textAlign = Paint.Align.CENTER
    }
    private val caption = context.getString(R.string.skip_cheer)
    private val bubble = Path().apply {
        moveTo(89f, 14f)
        lineTo(159f, 14f)
        cubicTo(191f, 14f, 191f, 66f, 159f, 66f)
        lineTo(99f, 66f)
        lineTo(78f, 75f)
        lineTo(84f, 63f)
        cubicTo(59f, 55f, 63f, 14f, 89f, 14f)
        close()
    }
    private var phase = 0f
    private val motion = ValueAnimator.ofFloat(0f, 1f).apply {
        duration = 960
        interpolator = LinearInterpolator()
        addUpdateListener {
            phase = it.animatedFraction
            visibility = if (phase >= 1f) GONE else VISIBLE
            invalidate()
        }
    }

    fun pop() {
        motion.cancel()
        motion.start()
    }

    fun reset() {
        motion.cancel()
        visibility = GONE
    }

    override fun onDetachedFromWindow() {
        reset()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        val enter = (phase / .24f).coerceAtMost(1f)
        val exit = ((phase - .78f) / .22f).coerceAtLeast(0f)
        val bounce = sin(enter * Math.PI).toFloat()
        canvas.save()
        canvas.scale(width / 224f, height / 112f)
        canvas.translate(8f + 36f * exit * exit, 8f - 6f * bounce)
        val scale = .42f + .58f * enter + .27f * bounce - .98f * exit * exit
        canvas.scale(scale, scale, 100f, 52f)
        canvas.rotate(-6f + 14f * (1f - enter), 100f, 52f)
        paint.style = Paint.Style.FILL
        paint.color = ink
        canvas.drawCircle(43f, 53f, 39f, paint)
        canvas.save()
        canvas.rotate(-12f * bounce, 43f, 53f)
        mascot.draw(canvas)
        canvas.restore()
        paint.strokeWidth = 5f
        paint.style = Paint.Style.STROKE
        canvas.drawPath(bubble, paint)
        paint.style = Paint.Style.FILL
        paint.color = mint
        canvas.drawPath(bubble, paint)
        paint.color = indigo
        canvas.drawText(caption, 124f, 50f, paint)
        paint.color = mint
        paint.strokeWidth = 4f
        canvas.drawLine(181f, 13f, 188f, 5f, paint)
        canvas.drawLine(188f, 24f, 201f, 20f, paint)
        canvas.drawLine(191f, 36f, 200f, 39f, paint)
        canvas.restore()
    }
}
