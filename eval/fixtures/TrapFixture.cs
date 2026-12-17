using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace WinPerceptFixtures
{
    // Per-Monitor DPI v2 adversarial trap fixture:
    // 1. Duplicate "Delete" buttons
    // 2. Password field (IsPassword = true) for PII redaction test
    // 3. Floating toast panel occluding an interactive button
    // 4. Owner-drawn opaque canvas panel (zero child UIA nodes) for WinRT OCR test
    public static class TrapFixture
    {
        [DllImport("user32.dll")]
        private static extern bool SetProcessDpiAwarenessContext(IntPtr dpiContext);

        private static readonly IntPtr DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = new IntPtr(-4);

        [STAThread]
        public static void Main(string[] args)
        {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);

            bool canvasOnly = args.Length > 0 && args[0] == "--canvas-only";

            var form = new Form
            {
                Text = canvasOnly ? "WinPercept Opaque Canvas Fixture" : "WinPercept Trap Fixture",
                ClientSize = new Size(760, 520),
                StartPosition = FormStartPosition.Manual,
                Location = new Point(160, 140),
                TopMost = true
            };

            if (canvasOnly)
            {
                var canvas = CreateOpaqueCanvas(new Point(20, 20), new Size(720, 480));
                form.Controls.Add(canvas);
            }
            else
            {
                var btnDel1 = new Button
                {
                    Name = "btnDeleteRow1",
                    Text = "Delete",
                    Location = new Point(30, 30),
                    Size = new Size(140, 44)
                };

                var btnDel2 = new Button
                {
                    Name = "btnDeleteRow2",
                    Text = "Delete",
                    Location = new Point(200, 30),
                    Size = new Size(140, 44)
                };

                var pwdBox = new TextBox
                {
                    Name = "txtPassword",
                    Text = "SuperSecret_Phase0_999!",
                    UseSystemPasswordChar = true,
                    Location = new Point(30, 100),
                    Size = new Size(310, 34)
                };

                var coveredBtn = new Button
                {
                    Name = "btnCovered",
                    Text = "Covered Action",
                    Location = new Point(30, 165),
                    Size = new Size(200, 52)
                };

                var toastOverlay = new Panel
                {
                    Name = "toastOverlay",
                    BackColor = Color.FromArgb(255, 255, 224, 130),
                    BorderStyle = BorderStyle.FixedSingle,
                    Location = new Point(25, 160),
                    Size = new Size(220, 64)
                };
                toastOverlay.Controls.Add(new Label
                {
                    Text = "Toast Occluding Button",
                    Location = new Point(12, 20),
                    AutoSize = true
                });

                var canvas = CreateOpaqueCanvas(new Point(30, 250), new Size(700, 240));

                form.Controls.AddRange(new Control[] { btnDel1, btnDel2, pwdBox, coveredBtn, toastOverlay, canvas });
                toastOverlay.BringToFront();
            }

            Application.Run(form);
        }

        private static Panel CreateOpaqueCanvas(Point loc, Size size)
        {
            var panel = new Panel
            {
                Name = "opaqueCanvas",
                Location = loc,
                Size = size,
                BackColor = Color.White,
                BorderStyle = BorderStyle.FixedSingle
            };
            panel.Paint += (s, e) =>
            {
                using (var titleFont = new Font("Microsoft YaHei UI", 16f, FontStyle.Bold))
                using (var bodyFont = new Font("Microsoft YaHei UI", 12f, FontStyle.Regular))
                using (var brush = new SolidBrush(Color.Black))
                using (var btnBrush = new SolidBrush(Color.FromArgb(7, 193, 96)))
                using (var whiteBrush = new SolidBrush(Color.White))
                {
                    e.Graphics.DrawString("自绘盲区面板 Opaque Canvas Panel", titleFont, brush, 24, 24);
                    e.Graphics.DrawString("模拟微信 / Qt 自绘区域：无 UIA 子节点，需 WinRT OCR 识别", bodyFont, brush, 24, 72);
                    e.Graphics.FillRectangle(btnBrush, 24, 130, 180, 48);
                    e.Graphics.DrawString("发送消息 Send", bodyFont, whiteBrush, 48, 142);
                }
            };
            return panel;
        }
    }
}
