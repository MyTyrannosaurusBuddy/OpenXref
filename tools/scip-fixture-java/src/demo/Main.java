package demo;

public class Main {
    public static int use() {
        int two = MathUtil.add(1, 2);
        int three = MathUtil.add(1, 2, 3);
        Animal dog = new Dog();
        String sound = dog.sound();
        Box<String> box = new Box<>("x");
        String value = box.get();
        return two + three + sound.length() + value.length() + dog.describe().length();
    }
}
