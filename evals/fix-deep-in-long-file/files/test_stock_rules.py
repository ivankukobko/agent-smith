import unittest

import stock_rules as s


class ReorderAtThePoint(unittest.TestCase):
    """An item exactly at its reorder point must be reordered, for every rule."""

    def test_fasteners_00(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.fasteners_00_needs_reorder(item))
        self.assertGreater(s.fasteners_00_order_quantity(item), 0)

    def test_paint_01(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.paint_01_needs_reorder(item))
        self.assertGreater(s.paint_01_order_quantity(item), 0)

    def test_lumber_02(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lumber_02_needs_reorder(item))
        self.assertGreater(s.lumber_02_order_quantity(item), 0)

    def test_plumbing_03(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.plumbing_03_needs_reorder(item))
        self.assertGreater(s.plumbing_03_order_quantity(item), 0)

    def test_electrical_04(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.electrical_04_needs_reorder(item))
        self.assertGreater(s.electrical_04_order_quantity(item), 0)

    def test_garden_05(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.garden_05_needs_reorder(item))
        self.assertGreater(s.garden_05_order_quantity(item), 0)

    def test_tools_06(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.tools_06_needs_reorder(item))
        self.assertGreater(s.tools_06_order_quantity(item), 0)

    def test_lighting_07(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lighting_07_needs_reorder(item))
        self.assertGreater(s.lighting_07_order_quantity(item), 0)

    def test_flooring_08(self):
        item = s.Item("x", on_hand=3 * 2, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.flooring_08_needs_reorder(item))
        self.assertGreater(s.flooring_08_order_quantity(item), 0)

    def test_hardware_09(self):
        item = s.Item("x", on_hand=3 * 6, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.hardware_09_needs_reorder(item))
        self.assertGreater(s.hardware_09_order_quantity(item), 0)

    def test_adhesives_10(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.adhesives_10_needs_reorder(item))
        self.assertGreater(s.adhesives_10_order_quantity(item), 0)

    def test_safety_11(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.safety_11_needs_reorder(item))
        self.assertGreater(s.safety_11_order_quantity(item), 0)

    def test_fasteners_12(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.fasteners_12_needs_reorder(item))
        self.assertGreater(s.fasteners_12_order_quantity(item), 0)

    def test_paint_13(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.paint_13_needs_reorder(item))
        self.assertGreater(s.paint_13_order_quantity(item), 0)

    def test_lumber_14(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lumber_14_needs_reorder(item))
        self.assertGreater(s.lumber_14_order_quantity(item), 0)

    def test_plumbing_15(self):
        item = s.Item("x", on_hand=3 * 9, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.plumbing_15_needs_reorder(item))
        self.assertGreater(s.plumbing_15_order_quantity(item), 0)

    def test_electrical_16(self):
        item = s.Item("x", on_hand=3 * 9, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.electrical_16_needs_reorder(item))
        self.assertGreater(s.electrical_16_order_quantity(item), 0)

    def test_garden_17(self):
        item = s.Item("x", on_hand=3 * 6, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.garden_17_needs_reorder(item))
        self.assertGreater(s.garden_17_order_quantity(item), 0)

    def test_tools_18(self):
        item = s.Item("x", on_hand=3 * 6, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.tools_18_needs_reorder(item))
        self.assertGreater(s.tools_18_order_quantity(item), 0)

    def test_lighting_19(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lighting_19_needs_reorder(item))
        self.assertGreater(s.lighting_19_order_quantity(item), 0)

    def test_flooring_20(self):
        item = s.Item("x", on_hand=3 * 6, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.flooring_20_needs_reorder(item))
        self.assertGreater(s.flooring_20_order_quantity(item), 0)

    def test_hardware_21(self):
        item = s.Item("x", on_hand=3 * 3, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.hardware_21_needs_reorder(item))
        self.assertGreater(s.hardware_21_order_quantity(item), 0)

    def test_adhesives_22(self):
        item = s.Item("x", on_hand=3 * 9, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.adhesives_22_needs_reorder(item))
        self.assertGreater(s.adhesives_22_order_quantity(item), 0)

    def test_safety_23(self):
        item = s.Item("x", on_hand=3 * 10, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.safety_23_needs_reorder(item))
        self.assertGreater(s.safety_23_order_quantity(item), 0)

    def test_fasteners_24(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.fasteners_24_needs_reorder(item))
        self.assertGreater(s.fasteners_24_order_quantity(item), 0)

    def test_paint_25(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.paint_25_needs_reorder(item))
        self.assertGreater(s.paint_25_order_quantity(item), 0)

    def test_lumber_26(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lumber_26_needs_reorder(item))
        self.assertGreater(s.lumber_26_order_quantity(item), 0)

    def test_plumbing_27(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.plumbing_27_needs_reorder(item))
        self.assertGreater(s.plumbing_27_order_quantity(item), 0)

    def test_electrical_28(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.electrical_28_needs_reorder(item))
        self.assertGreater(s.electrical_28_order_quantity(item), 0)

    def test_garden_29(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.garden_29_needs_reorder(item))
        self.assertGreater(s.garden_29_order_quantity(item), 0)

    def test_tools_30(self):
        item = s.Item("x", on_hand=3 * 9, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.tools_30_needs_reorder(item))
        self.assertGreater(s.tools_30_order_quantity(item), 0)

    def test_lighting_31(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lighting_31_needs_reorder(item))
        self.assertGreater(s.lighting_31_order_quantity(item), 0)

    def test_flooring_32(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.flooring_32_needs_reorder(item))
        self.assertGreater(s.flooring_32_order_quantity(item), 0)

    def test_hardware_33(self):
        item = s.Item("x", on_hand=3 * 6, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.hardware_33_needs_reorder(item))
        self.assertGreater(s.hardware_33_order_quantity(item), 0)

    def test_adhesives_34(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.adhesives_34_needs_reorder(item))
        self.assertGreater(s.adhesives_34_order_quantity(item), 0)

    def test_safety_35(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.safety_35_needs_reorder(item))
        self.assertGreater(s.safety_35_order_quantity(item), 0)

    def test_fasteners_36(self):
        item = s.Item("x", on_hand=3 * 9, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.fasteners_36_needs_reorder(item))
        self.assertGreater(s.fasteners_36_order_quantity(item), 0)

    def test_paint_37(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.paint_37_needs_reorder(item))
        self.assertGreater(s.paint_37_order_quantity(item), 0)

    def test_lumber_38(self):
        item = s.Item("x", on_hand=3 * 2, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lumber_38_needs_reorder(item))
        self.assertGreater(s.lumber_38_order_quantity(item), 0)

    def test_plumbing_39(self):
        item = s.Item("x", on_hand=3 * 3, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.plumbing_39_needs_reorder(item))
        self.assertGreater(s.plumbing_39_order_quantity(item), 0)

    def test_electrical_40(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.electrical_40_needs_reorder(item))
        self.assertGreater(s.electrical_40_order_quantity(item), 0)

    def test_garden_41(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.garden_41_needs_reorder(item))
        self.assertGreater(s.garden_41_order_quantity(item), 0)

    def test_tools_42(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.tools_42_needs_reorder(item))
        self.assertGreater(s.tools_42_order_quantity(item), 0)

    def test_lighting_43(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lighting_43_needs_reorder(item))
        self.assertGreater(s.lighting_43_order_quantity(item), 0)

    def test_flooring_44(self):
        item = s.Item("x", on_hand=3 * 3, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.flooring_44_needs_reorder(item))
        self.assertGreater(s.flooring_44_order_quantity(item), 0)

    def test_hardware_45(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.hardware_45_needs_reorder(item))
        self.assertGreater(s.hardware_45_order_quantity(item), 0)

    def test_adhesives_46(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.adhesives_46_needs_reorder(item))
        self.assertGreater(s.adhesives_46_order_quantity(item), 0)

    def test_safety_47(self):
        item = s.Item("x", on_hand=3 * 10, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.safety_47_needs_reorder(item))
        self.assertGreater(s.safety_47_order_quantity(item), 0)

    def test_fasteners_48(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.fasteners_48_needs_reorder(item))
        self.assertGreater(s.fasteners_48_order_quantity(item), 0)

    def test_paint_49(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.paint_49_needs_reorder(item))
        self.assertGreater(s.paint_49_order_quantity(item), 0)

    def test_lumber_50(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lumber_50_needs_reorder(item))
        self.assertGreater(s.lumber_50_order_quantity(item), 0)

    def test_plumbing_51(self):
        item = s.Item("x", on_hand=3 * 3, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.plumbing_51_needs_reorder(item))
        self.assertGreater(s.plumbing_51_order_quantity(item), 0)

    def test_electrical_52(self):
        item = s.Item("x", on_hand=3 * 4, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.electrical_52_needs_reorder(item))
        self.assertGreater(s.electrical_52_order_quantity(item), 0)

    def test_garden_53(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.garden_53_needs_reorder(item))
        self.assertGreater(s.garden_53_order_quantity(item), 0)

    def test_tools_54(self):
        item = s.Item("x", on_hand=3 * 8, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.tools_54_needs_reorder(item))
        self.assertGreater(s.tools_54_order_quantity(item), 0)

    def test_lighting_55(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.lighting_55_needs_reorder(item))
        self.assertGreater(s.lighting_55_order_quantity(item), 0)

    def test_flooring_56(self):
        item = s.Item("x", on_hand=3 * 9, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.flooring_56_needs_reorder(item))
        self.assertGreater(s.flooring_56_order_quantity(item), 0)

    def test_hardware_57(self):
        item = s.Item("x", on_hand=3 * 5, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.hardware_57_needs_reorder(item))
        self.assertGreater(s.hardware_57_order_quantity(item), 0)

    def test_adhesives_58(self):
        item = s.Item("x", on_hand=3 * 6, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.adhesives_58_needs_reorder(item))
        self.assertGreater(s.adhesives_58_order_quantity(item), 0)

    def test_safety_59(self):
        item = s.Item("x", on_hand=3 * 7, weekly_sales=3, unit_cost=2.0)
        self.assertTrue(s.safety_59_needs_reorder(item))
        self.assertGreater(s.safety_59_order_quantity(item), 0)



if __name__ == "__main__":
    unittest.main()
