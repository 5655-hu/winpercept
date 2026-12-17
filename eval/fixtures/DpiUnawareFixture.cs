using System;
using System.Drawing;
using System.Windows.Forms;

namespace WinPerceptFixtures
{
    // Intentionally compiled WITHOUT a DPI-aware manifest or SetProcessDpiAwarenessContext
    // so Windows treats this process as DPI_AWARENESS_UNAWARE (bitmap-scaled at 125%/150%).
    public static class DpiUnawareFixture
    {
        [STAThread]
        public static void Main(string[] args)
        {
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);

            var form = new Form
            {
                Text = "WinPercept DPI-Unaware Fixture",
                ClientSize = new Size(460, 260),
                StartPosition = FormStartPosition.Manual,
                Location = new Point(120, 120),
                TopMost = true
            };

            var title = new Label
            {
                Text = "DPI-Unaware Legacy WinForms App (100% logical, OS-scaled)",
                Location = new Point(20, 20),
                AutoSize = true
            };

            var input = new TextBox
            {
                Name = "txtNote",
                Text = "Test DPI Coordinate Mapping",
                Location = new Point(20, 60),
                Size = new Size(400, 28)
            };

            var btnSave = new Button
            {
                Name = "btnSave",
                Text = "Save Draft",
                Location = new Point(20, 120),
                Size = new Size(120, 40)
            };

            var btnSubmit = new Button
            {
                Name = "btnSubmit",
                Text = "Submit Form",
                Location = new Point(160, 120),
                Size = new Size(120, 40)
            };

            var btnCancel = new Button
            {
                Name = "btnCancel",
                Text = "Cancel",
                Location = new Point(300, 120),
                Size = new Size(120, 40)
            };

            form.Controls.AddRange(new Control[] { title, input, btnSave, btnSubmit, btnCancel });
            Application.Run(form);
        }
    }
}
