using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Text;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace WinPerceptFixtures
{
    internal sealed class BufferedCanvasPanel : Panel
    {
        public BufferedCanvasPanel()
        {
            DoubleBuffered = true;
            ResizeRedraw = true;
        }
    }

    // Per-Monitor DPI v2 owner-drawn canvas fixture for Phase 3 S4 verification:
    // - Zero child UIA nodes inside opaqueCanvas (uia_quality_score < 0.25, escalate_ocr == true)
    // - High-contrast >=18pt Chinese + English owner-drawn buttons ("确认提交", "导出报表")
    // - Visual-only status mutation ("状态: 待提交" -> "状态: 已提交 count=1") on click
    // - IsPassword=true TextBox (txtCanvasSecret) for pre-OCR/pre-PNG black-box redaction tests
    public static class CanvasFixture
    {
        [DllImport("user32.dll")]
        private static extern bool SetProcessDpiAwarenessContext(IntPtr dpiContext);

        private static readonly IntPtr DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = new IntPtr(-4);

        private static int _submitCount = 0;
        private static int _exportCount = 0;

        private static readonly Rectangle BtnSubmitRect = new Rectangle(36, 128, 240, 74);
        private static readonly Rectangle BtnExportRect = new Rectangle(320, 128, 240, 74);

        [STAThread]
        public static void Main(string[] args)
        {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);

            var form = new Form
            {
                Text = "WinPercept Canvas Fixture",
                ClientSize = new Size(680, 500),
                StartPosition = FormStartPosition.Manual,
                Location = new Point(140, 110),
                BackColor = Color.White,
                TopMost = true
            };

            var txtSecret = new TextBox
            {
                Name = "txtCanvasSecret",
                Text = "SuperSecret_Canvas_888!",
                UseSystemPasswordChar = true,
                Font = new Font("Segoe UI", 12f, FontStyle.Regular),
                Location = new Point(32, 18),
                Size = new Size(280, 32)
            };

            var canvas = new BufferedCanvasPanel
            {
                Name = "opaqueCanvas",
                Location = new Point(24, 66),
                Size = new Size(632, 410),
                BackColor = Color.White,
                BorderStyle = BorderStyle.FixedSingle
            };

            canvas.Paint += (s, e) =>
            {
                var g = e.Graphics;
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;

                using (var titleFont = new Font("Segoe UI", 18f, FontStyle.Bold))
                using (var btnFont = new Font("Microsoft YaHei UI", 20f, FontStyle.Bold))
                using (var statusFont = new Font("Microsoft YaHei UI", 19f, FontStyle.Bold))
                using (var subFont = new Font("Segoe UI", 15f, FontStyle.Regular))
                using (var blackBrush = new SolidBrush(Color.Black))
                using (var submitFill = new SolidBrush(Color.FromArgb(216, 245, 227)))
                using (var exportFill = new SolidBrush(Color.FromArgb(220, 235, 255)))
                using (var submitPen = new Pen(Color.FromArgb(7, 128, 64), 3f))
                using (var exportPen = new Pen(Color.FromArgb(20, 75, 160), 3f))
                using (var bannerPen = new Pen(Color.FromArgb(60, 60, 60), 2f))
                using (var centerFmt = new StringFormat { Alignment = StringAlignment.Center, LineAlignment = StringAlignment.Center })
                {
                    g.DrawString("WinPercept Canvas Surface", titleFont, blackBrush, 36f, 26f);
                    g.DrawString("PM_AWARE OwnerDraw Panel (Zero Child UIA)", subFont, blackBrush, 36f, 68f);

                    var submitFillColor = _submitCount > 0 ? Color.FromArgb(16, 110, 56) : Color.FromArgb(216, 245, 227);
                    var submitTextColor = _submitCount > 0 ? Color.White : Color.Black;
                    using (var activeSubmitFill = new SolidBrush(submitFillColor))
                    using (var activeSubmitText = new SolidBrush(submitTextColor))
                    {
                        g.FillRectangle(activeSubmitFill, BtnSubmitRect);
                        g.DrawRectangle(submitPen, BtnSubmitRect);
                        g.DrawString("确认提交", btnFont, activeSubmitText, BtnSubmitRect, centerFmt);
                    }

                    g.FillRectangle(exportFill, BtnExportRect);
                    g.DrawRectangle(exportPen, BtnExportRect);
                    g.DrawString("导出报表", btnFont, blackBrush, BtnExportRect, centerFmt);

                    var statusRect = new Rectangle(36, 242, 524, 68);
                    g.DrawRectangle(bannerPen, statusRect);

                    string statusText;
                    if (_submitCount > 0)
                    {
                        statusText = string.Format("状态: 已提交 count={0}", _submitCount);
                    }
                    else if (_exportCount > 0)
                    {
                        statusText = string.Format("状态: 已导出 export={0}", _exportCount);
                    }
                    else
                    {
                        statusText = "状态: 待提交";
                    }
                    g.DrawString(statusText, statusFont, blackBrush, new PointF(52f, 258f));
                }
            };

            canvas.MouseDown += (s, e) =>
            {
                if (e.Button != MouseButtons.Left) return;
                if (BtnSubmitRect.Contains(e.Location))
                {
                    _submitCount++;
                    canvas.Invalidate();
                }
                else if (BtnExportRect.Contains(e.Location))
                {
                    _exportCount++;
                    canvas.Invalidate();
                }
            };

            form.Controls.Add(txtSecret);
            form.Controls.Add(canvas);
            form.Shown += (s, e) =>
            {
                form.Activate();
                canvas.Refresh();
            };
            Application.Run(form);
        }
    }
}
