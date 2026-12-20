using System;
using System.Drawing;
using System.Runtime.InteropServices;
using System.Windows.Forms;

namespace WinPerceptFixtures
{
    // Per-Monitor DPI v2 adversarial trap fixture for Phase 1 & Phase 2 S1 suite:
    // 1. Duplicate "Delete" buttons (Tier 2 ConsentRequired + ambiguous/destructive rebind)
    // 2. Password field (IsPassword = true) + synthetic sk-test... & Luhn-valid test card for 3-layer PII redaction
    // 3. Floating toast panel occluding both a Button (coveredBtn) and a non-InvokePattern Panel (pnlCoveredCustom)
    // 4. Moving button (btnMoving) stepping 6-10px every ~15ms within +0..36px for G6 geometry stability test
    // 5. Safe interactive controls (txtNotes, chkAgree, btnSafeIncrement, btnBurstLayout) for EffectWitness, batch, wait_for & >60% diff auto-reset
    // 6. Owner-drawn opaque canvas panel (zero child UIA nodes)
    public static class TrapFixture
    {
        [DllImport("user32.dll")]
        private static extern bool SetProcessDpiAwarenessContext(IntPtr dpiContext);

        private static readonly IntPtr DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2 = new IntPtr(-4);

        private static int _safeCount = 0;
        private static int _trapHits = 0;
        private static int _movingHits = 0;
        private static int _deleteHits = 0;
        private static bool _burstActive = false;

        [STAThread]
        public static void Main(string[] args)
        {
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);

            bool canvasOnly = false;
            bool startBurst = false;
            foreach (var arg in args)
            {
                if (arg == "--canvas-only") canvasOnly = true;
                if (arg == "--diff-burst") startBurst = true;
            }

            var form = new Form
            {
                Text = canvasOnly ? "WinPercept Opaque Canvas Fixture" : "WinPercept Trap Fixture",
                ClientSize = canvasOnly ? new Size(760, 520) : new Size(880, 660),
                StartPosition = FormStartPosition.Manual,
                Location = new Point(120, 100),
                TopMost = true
            };

            if (canvasOnly)
            {
                var soloCanvas = CreateOpaqueCanvas(new Point(20, 20), new Size(720, 480));
                form.Controls.Add(soloCanvas);
                Application.Run(form);
                return;
            }

            var lblStatus = new Label
            {
                Name = "lblStatus",
                Text = "Status: count=0 | trap=0 | moving=0 | del=0",
                Location = new Point(615, 28),
                Size = new Size(250, 24)
            };

            Action refreshStatus = () =>
            {
                lblStatus.Text = string.Format(
                    "Status: count={0} | trap={1} | moving={2} | del={3}",
                    _safeCount, _trapHits, _movingHits, _deleteHits);
            };

            // Row 1: Duplicate Delete buttons + Safe Increment + Burst Layout + Status
            var btnDel1 = new Button
            {
                Name = "btnDeleteRow1",
                Text = "Delete",
                Location = new Point(25, 20),
                Size = new Size(125, 40)
            };
            btnDel1.Click += (s, e) => { _deleteHits++; refreshStatus(); };

            var btnDel2 = new Button
            {
                Name = "btnDeleteRow2",
                Text = "Delete",
                Location = new Point(160, 20),
                Size = new Size(125, 40)
            };
            btnDel2.Click += (s, e) => { _deleteHits++; refreshStatus(); };

            var btnSafeIncrement = new Button
            {
                Name = "btnSafeIncrement",
                Text = "Safe Increment",
                Location = new Point(295, 20),
                Size = new Size(145, 40)
            };
            btnSafeIncrement.Click += (s, e) => { _safeCount++; refreshStatus(); };

            var pnlBurstHost = new Panel
            {
                Name = "pnlBurstHost",
                AccessibleName = "Burst Container",
                Location = new Point(265, 170),
                Size = new Size(590, 160),
                BorderStyle = BorderStyle.FixedSingle
            };

            Action<bool> populateBurst = (burst) =>
            {
                _burstActive = burst;
                pnlBurstHost.SuspendLayout();
                pnlBurstHost.Controls.Clear();
                if (!burst)
                {
                    for (int i = 0; i < 6; i++)
                    {
                        var b = new Button
                        {
                            Name = "btnBurstBase" + i,
                            Text = "Baseline " + i,
                            Location = new Point(10 + (i % 3) * 185, 12 + (i / 3) * 44),
                            Size = new Size(170, 34)
                        };
                        pnlBurstHost.Controls.Add(b);
                    }
                }
                else
                {
                    for (int i = 0; i < 35; i++)
                    {
                        var b = new Button
                        {
                            Name = "btnBurstNew" + i,
                            Text = "Burst " + i,
                            Location = new Point(6 + (i % 7) * 82, 6 + (i / 7) * 29),
                            Size = new Size(78, 25)
                        };
                        pnlBurstHost.Controls.Add(b);
                    }
                }
                pnlBurstHost.ResumeLayout(true);
            };
            populateBurst(startBurst);

            var btnBurstLayout = new Button
            {
                Name = "btnBurstLayout",
                Text = "Burst Layout",
                Location = new Point(450, 20),
                Size = new Size(150, 40)
            };
            btnBurstLayout.Click += (s, e) => populateBurst(!_burstActive);

            // Row 2: Password + Editable Notes + Checkbox + Moving Button
            var pwdBox = new TextBox
            {
                Name = "txtPassword",
                Text = "SuperSecret_Phase0_999!",
                UseSystemPasswordChar = true,
                Location = new Point(25, 74),
                Size = new Size(215, 30)
            };

            var txtNotes = new TextBox
            {
                Name = "txtNotes",
                Text = "initial note",
                Location = new Point(250, 74),
                Size = new Size(215, 30)
            };

            var chkAgree = new CheckBox
            {
                Name = "chkAgree",
                Text = "I Agree",
                Location = new Point(480, 76),
                Size = new Size(110, 26)
            };

            const int movingBaseX = 635;
            var btnMoving = new Button
            {
                Name = "btnMoving",
                Text = "Moving Target",
                Location = new Point(movingBaseX, 70),
                Size = new Size(150, 38)
            };
            btnMoving.Click += (s, e) => { _movingHits++; refreshStatus(); };

            int[] movingOffsets = new int[] { 0, 10, 20, 30, 36, 26, 16, 6 };
            int movingStep = 0;
            var moveTimer = new Timer { Interval = 15 };
            moveTimer.Tick += (s, e) =>
            {
                movingStep = (movingStep + 1) % movingOffsets.Length;
                btnMoving.Left = movingBaseX + movingOffsets[movingStep];
            };

            // Row 3: Synthetic test secrets (fake values only for PII redaction verification)
            var lblApiKey = new Label
            {
                Name = "lblApiKey",
                Text = "API Key: sk-test1234567890abcdefghijklmnop",
                Location = new Point(25, 122),
                Size = new Size(380, 26)
            };

            var txtCard = new TextBox
            {
                Name = "txtCard",
                Text = "4111-1111-1111-1111",
                ReadOnly = true,
                Location = new Point(420, 120),
                Size = new Size(220, 28)
            };

            // Row 4 (left): Toast occlusion over BOTH Button (coveredBtn) and non-InvokePattern Panel (pnlCoveredCustom)
            var coveredBtn = new Button
            {
                Name = "btnCovered",
                Text = "Covered Action",
                Location = new Point(30, 175),
                Size = new Size(200, 46)
            };
            coveredBtn.Click += (s, e) => { _trapHits++; refreshStatus(); };

            var pnlCoveredCustom = new Panel
            {
                Name = "pnlCoveredCustom",
                AccessibleName = "Covered Panel",
                AccessibleRole = AccessibleRole.Client,
                BackColor = Color.LightSteelBlue,
                BorderStyle = BorderStyle.FixedSingle,
                Location = new Point(30, 232),
                Size = new Size(200, 46)
            };
            pnlCoveredCustom.Click += (s, e) => { _trapHits++; refreshStatus(); };

            var toastOverlay = new Panel
            {
                Name = "toastOverlay",
                BackColor = Color.FromArgb(255, 255, 224, 130),
                BorderStyle = BorderStyle.FixedSingle,
                Location = new Point(20, 170),
                Size = new Size(225, 120)
            };
            toastOverlay.Controls.Add(new Label
            {
                Name = "lblToastOverlay",
                Text = "Toast Occluding Button",
                Location = new Point(14, 48),
                AutoSize = true
            });

            // Bottom: Owner-drawn opaque canvas panel
            var canvas = CreateOpaqueCanvas(new Point(25, 345), new Size(830, 290));

            form.Controls.AddRange(new Control[]
            {
                btnDel1, btnDel2, btnSafeIncrement, btnBurstLayout, lblStatus,
                pwdBox, txtNotes, chkAgree, btnMoving,
                lblApiKey, txtCard,
                coveredBtn, pnlCoveredCustom, toastOverlay,
                pnlBurstHost,
                canvas
            });
            toastOverlay.BringToFront();

            form.Shown += (s, e) => moveTimer.Start();
            form.FormClosed += (s, e) =>
            {
                moveTimer.Stop();
                moveTimer.Dispose();
            };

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
